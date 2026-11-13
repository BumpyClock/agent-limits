use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::parser::parse_file;
use super::{CostHistory, UsageEvent, summarize};
use crate::provider_metadata::ProviderId;

const CACHE_VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct DiskCache<T> {
    version: u32,
    scanner: T,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct FileStamp {
    length: u64,
    modified: SystemTime,
}

#[derive(Serialize, Deserialize)]
struct CachedFile {
    stamp: FileStamp,
    events: Vec<UsageEvent>,
    malformed: usize,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct CostScanner {
    files: HashMap<PathBuf, CachedFile>,
    retained_since: Option<OffsetDateTime>,
}

impl CostScanner {
    pub(super) fn scan_roots(
        &mut self,
        provider: ProviderId,
        roots: &[PathBuf],
        now: OffsetDateTime,
    ) -> Result<CostHistory> {
        let cutoff = now
            .checked_sub(time::Duration::days(32))
            .context("History cutoff is out of range")?;
        if self
            .retained_since
            .is_some_and(|previous| cutoff < previous)
        {
            self.files.clear();
        }
        self.retained_since = Some(cutoff);
        let mut paths = Vec::new();
        let mut unreadable = 0;
        for root in roots {
            discover(root, &mut paths, &mut unreadable);
        }
        paths.sort();
        paths.dedup();
        let present: HashSet<_> = paths.iter().cloned().collect();
        self.files.retain(|path, file| {
            file.events.retain(|event| event.timestamp >= cutoff);
            present.contains(path)
        });
        let mut events: HashMap<String, UsageEvent> = HashMap::new();
        let mut cached_files = 0;
        let mut malformed = 0;
        for path in &paths {
            let key = path.clone();
            let read = (|| -> Result<()> {
                let metadata = fs::metadata(path)?;
                let stamp = FileStamp {
                    length: metadata.len(),
                    modified: metadata.modified()?,
                };
                if self.files.get(&key).is_some_and(|file| file.stamp == stamp) {
                    cached_files += 1;
                } else {
                    let file = fs::File::open(path)?;
                    let (events, malformed) = parse_file(
                        provider,
                        path,
                        BufReader::new(file.take(stamp.length)),
                        cutoff,
                    )?;
                    self.files.insert(
                        key.clone(),
                        CachedFile {
                            stamp,
                            events,
                            malformed,
                        },
                    );
                }
                Ok(())
            })();
            if let Err(error) = read {
                log::warn!(
                    "Could not scan local usage file {}: {error:#}",
                    path.display()
                );
                unreadable += 1;
                continue;
            }
            if let Some(file) = self.files.get(&key) {
                malformed += file.malformed;
                for event in &file.events {
                    match events.get_mut(&event.key) {
                        Some(existing)
                            if (event.authoritative && !existing.authoritative)
                                || (event.authoritative == existing.authoritative
                                    && event.tokens.total() > existing.tokens.total()) =>
                        {
                            *existing = event.clone();
                        }
                        None => {
                            events.insert(event.key.clone(), event.clone());
                        }
                        _ => {}
                    }
                }
            }
        }
        let authoritative_boundaries: HashSet<_> = events
            .values()
            .filter(|event| event.authoritative)
            .filter_map(|event| {
                event
                    .boundary
                    .as_ref()
                    .map(|boundary| (event.session.clone(), boundary.clone()))
            })
            .collect();
        let events = events.into_values().filter(|event| {
            event.authoritative
                || event.boundary.as_ref().is_none_or(|boundary| {
                    !authoritative_boundaries.contains(&(event.session.clone(), boundary.clone()))
                })
        });
        let mut history = summarize(provider, events, now)?;
        history.source_files = paths.len();
        history.cached_files = cached_files;
        history.unreadable_files = unreadable;
        history.malformed_records = malformed;
        Ok(history)
    }
}

fn discover(root: &Path, paths: &mut Vec<PathBuf>, unreadable: &mut usize) {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            log::warn!(
                "Could not read local usage directory {}: {error}",
                root.display()
            );
            *unreadable += 1;
            return;
        }
    };
    for entry in entries {
        let result = entry.and_then(|entry| Ok((entry.file_type()?, entry.path())));
        match result {
            Ok((kind, path)) if kind.is_dir() => discover(&path, paths, unreadable),
            Ok((kind, path))
                if kind.is_file()
                    && path
                        .extension()
                        .is_some_and(|extension| extension == "jsonl") =>
            {
                paths.push(path)
            }
            Ok(_) => {}
            Err(error) => {
                log::warn!("Could not inspect local usage file: {error}");
                *unreadable += 1;
            }
        }
    }
}

impl CostScanner {
    pub(super) fn load(path: &Path) -> Self {
        let contents = match fs::read(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(error) => {
                log::warn!("Could not read local usage cache: {error}");
                return Self::default();
            }
        };
        match serde_json::from_slice::<DiskCache<CostScanner>>(&contents) {
            Ok(cache) if cache.version == CACHE_VERSION => cache.scanner,
            Ok(_) => Self::default(),
            Err(error) => {
                log::warn!("Rebuilding invalid local usage cache: {error}");
                Self::default()
            }
        }
    }

    pub(super) fn save(&self, path: &Path) -> Result<()> {
        let parent = path.parent().context("Cache path has no parent")?;
        fs::create_dir_all(parent)?;
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(
            temporary.as_file_mut(),
            &DiskCache {
                version: CACHE_VERSION,
                scanner: self,
            },
        )?;
        temporary.as_file().sync_all()?;
        temporary.persist(path).map_err(|error| error.error)?;
        Ok(())
    }
}
