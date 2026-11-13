//! Read-only browser imports. Secrets deliberately do not implement Debug.
use crate::config::ProviderCookieSource;
use rusqlite::Connection;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImportError {
    Absent,
    Denied,
    UnavailableWithoutInteraction,
    Unsupported,
    Database,
    Disabled,
    InvalidManual,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Provenance {
    pub browser: String,
    pub profile: PathBuf,
}
#[derive(Clone)]
pub struct Session {
    pub provenance: Provenance,
    pub header: String,
}
pub struct Discovery {
    pub sessions: Vec<Session>,
    pub failures: Vec<(Provenance, ImportError)>,
}

fn io_error(error: std::io::Error) -> ImportError {
    match error.kind() {
        std::io::ErrorKind::NotFound => ImportError::Absent,
        std::io::ErrorKind::PermissionDenied => ImportError::Denied,
        _ => ImportError::Database,
    }
}

/// Copies the database and committed WAL without opening the browser's database.
/// A changing source is rejected instead of exposing a torn snapshot. Recovery
/// and SQLite shared-memory writes occur only inside the temporary directory.
pub fn with_sqlite_snapshot<T>(
    path: &Path,
    read: impl FnOnce(&Connection) -> Result<T, ImportError>,
) -> Result<T, ImportError> {
    let directory = tempfile::tempdir().map_err(io_error)?;
    let target = directory.path().join("Cookies");
    let wal = PathBuf::from(format!("{}-wal", path.display()));
    let fingerprint =
        |file: &Path| -> Result<Option<(u64, Option<std::time::SystemTime>)>, ImportError> {
            match std::fs::metadata(file) {
                Ok(metadata) => Ok(Some((metadata.len(), metadata.modified().ok()))),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(io_error(error)),
            }
        };
    let before = (fingerprint(path)?, fingerprint(&wal)?);
    std::fs::copy(path, &target).map_err(io_error)?;
    if before.1.is_some() {
        std::fs::copy(&wal, directory.path().join("Cookies-wal")).map_err(io_error)?;
    }
    if before != (fingerprint(path)?, fingerprint(&wal)?) {
        return Err(ImportError::Database);
    }
    let connection = Connection::open(&target).map_err(|_| ImportError::Database)?;
    connection
        .pragma_update(None, "query_only", true)
        .map_err(|_| ImportError::Database)?;
    read(&connection)
}

pub fn read_profile(
    path: &Path,
    provenance: Provenance,
    gecko: bool,
    domains: &[&str],
    session_names: &[&str],
    now: i64,
) -> Result<Session, ImportError> {
    with_sqlite_snapshot(path, |connection| {
        let sql = if gecko {
            "SELECT host,name,value,expiry,X'' FROM moz_cookies WHERE originAttributes = ''"
        } else {
            "SELECT host_key,name,value,expires_utc,encrypted_value FROM cookies"
        };
        let mut statement = connection.prepare(sql).map_err(|_| ImportError::Database)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, Vec<u8>>(4)?,
                ))
            })
            .map_err(|_| ImportError::Database)?;
        let mut cookies = Vec::new();
        let mut has_session = false;
        let mut key = None;
        for row in rows {
            let (domain, name, mut value, expiry, ciphertext) =
                row.map_err(|_| ImportError::Database)?;
            let host_key = domain.clone();
            let domain = domain.trim_start_matches('.');
            if !domains
                .iter()
                .any(|allowed| domain == *allowed || domain.ends_with(&format!(".{allowed}")))
            {
                continue;
            }
            let expiry = if gecko || expiry == 0 {
                expiry
            } else {
                expiry / 1_000_000 - 11_644_473_600
            };
            if expiry != 0 && expiry <= now {
                continue;
            }
            if value.is_empty() && !ciphertext.is_empty() {
                if key.is_none() {
                    key = Some(safe_storage_key(&provenance.browser)?);
                }
                let version: i64 = connection
                    .query_row(
                        "SELECT CAST(value AS TEXT) FROM meta WHERE key='version'",
                        [],
                        |row| row.get::<_, String>(0),
                    )
                    .map_err(|_| ImportError::Database)?
                    .parse()
                    .map_err(|_| ImportError::Database)?;
                value = decrypt_chromium(
                    &ciphertext,
                    key.as_ref().ok_or(ImportError::Denied)?,
                    &host_key,
                    version,
                )?;
            }
            if value.is_empty()
                || name.contains(['\r', '\n', ';', '='])
                || value.contains(['\r', '\n', ';'])
            {
                continue;
            }
            has_session |= session_names.contains(&name.as_str());
            cookies.push(format!("{name}={value}"));
        }
        if !has_session {
            return Err(ImportError::Absent);
        }
        Ok(Session {
            provenance,
            header: cookies.join("; "),
        })
    })
}

/// Cookie discovery reads current on-disk state. Only browser credential lookup
/// results are cached; provider sessions use the explicit scoped SessionCache.
pub fn discover(home: &Path, domains: &[&str], names: &[&str], now: i64) -> Discovery {
    discover_inner(home, domains, names, now, false)
}

fn discover_inner(
    home: &Path,
    domains: &[&str],
    names: &[&str],
    now: i64,
    first_only: bool,
) -> Discovery {
    let mut result = Discovery {
        sessions: Vec::new(),
        failures: Vec::new(),
    };
    if !cfg!(target_os = "macos") {
        result.failures.push((
            Provenance {
                browser: "platform".into(),
                profile: home.into(),
            },
            ImportError::Unsupported,
        ));
        return result;
    }
    for path in safari_paths(home, &mut result.failures) {
        let provenance = Provenance {
            browser: "Safari".into(),
            profile: path.clone(),
        };
        match std::fs::read(&path)
            .map_err(io_error)
            .and_then(|bytes| parse_safari(&bytes, provenance.clone(), domains, names, now))
        {
            Ok(session) => {
                result.sessions.push(session);
                if first_only {
                    return result;
                }
            }
            Err(error) => result.failures.push((provenance, error)),
        }
    }
    for (browser, relative, gecko) in CATALOG {
        let root = home.join("Library/Application Support").join(relative);
        let entries = match std::fs::read_dir(&root) {
            Ok(entries) => entries,
            Err(error) => {
                result.failures.push((
                    Provenance {
                        browser: (*browser).into(),
                        profile: root,
                    },
                    io_error(error),
                ));
                continue;
            }
        };
        let mut profiles = Vec::new();
        for entry in entries {
            match entry {
                Ok(entry) => profiles.push(entry.path()),
                Err(error) => result.failures.push((
                    Provenance {
                        browser: (*browser).into(),
                        profile: root.clone(),
                    },
                    io_error(error),
                )),
            }
        }
        profiles.retain(|path| {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            path.is_dir()
                && !name.starts_with('.')
                && if *gecko {
                    gecko_channel_matches(path, browser)
                } else {
                    name == "Default" || name.starts_with("Profile ") || name.starts_with("user-")
                }
        });
        profiles.sort_by_key(|path| {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            if *gecko {
                let name = name.to_lowercase();
                (
                    if name.contains("default-release") {
                        0
                    } else if name.contains("default") {
                        1
                    } else {
                        2
                    },
                    name,
                )
            } else {
                (0, name)
            }
        });
        for profile in profiles {
            for store in if *gecko {
                vec!["cookies.sqlite"]
            } else {
                vec!["Cookies", "Network/Cookies"]
            } {
                let provenance = Provenance {
                    browser: (*browser).into(),
                    profile: profile.clone(),
                };
                match read_profile(
                    &profile.join(store),
                    provenance.clone(),
                    *gecko,
                    domains,
                    names,
                    now,
                ) {
                    Ok(session) => {
                        result.sessions.push(session);
                        if first_only {
                            return result;
                        }
                    }
                    Err(error) => result.failures.push((provenance, error)),
                }
            }
        }
    }
    result
}

pub fn resolve(
    source: Option<&ProviderCookieSource>,
    manual: Option<&str>,
    domains: &[&str],
    names: &[&str],
    now: i64,
) -> Result<String, ImportError> {
    match source.unwrap_or(&ProviderCookieSource::Auto) {
        ProviderCookieSource::Off => Err(ImportError::Disabled),
        ProviderCookieSource::Manual => manual
            .map(str::trim)
            .filter(|header| !header.contains(['\r', '\n']))
            .map(|header| {
                if header
                    .get(..7)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("cookie:"))
                {
                    header.get(7..).unwrap_or_default().trim()
                } else {
                    header
                }
            })
            .filter(|header| !header.is_empty())
            .map(str::to_owned)
            .ok_or(ImportError::InvalidManual),
        ProviderCookieSource::Auto => {
            let home = dirs::home_dir().ok_or(ImportError::Absent)?;
            let discovery = discover_inner(&home, domains, names, now, true);
            discovery
                .sessions
                .into_iter()
                .next()
                .map(|session| session.header)
                .ok_or_else(|| {
                    discovery
                        .failures
                        .into_iter()
                        .map(|(_, error)| error)
                        .find(|error| *error != ImportError::Absent)
                        .unwrap_or(ImportError::Absent)
                })
        }
    }
}

const CATALOG: &[(&str, &str, bool)] = &[
    ("Chrome", "Google/Chrome", false),
    ("Microsoft Edge", "Microsoft Edge", false),
    ("Brave", "BraveSoftware/Brave-Browser", false),
    ("Arc", "Arc/User Data", false),
    ("Dia", "Dia/User Data", false),
    ("ChatGPT Atlas", "com.openai.atlas/browser-data/host", false),
    ("Chromium", "Chromium", false),
    ("Helium", "net.imput.helium", false),
    ("Vivaldi", "Vivaldi", false),
    ("Yandex Browser", "Yandex/YandexBrowser", false),
    ("Firefox", "Firefox/Profiles", true),
    ("Firefox Beta", "Firefox/Profiles", true),
    ("Firefox Developer Edition", "Firefox/Profiles", true),
    ("Firefox Nightly", "Firefox/Profiles", true),
    ("Zen", "zen/Profiles", true),
    ("Chrome Beta", "Google/Chrome Beta", false),
    ("Chrome Canary", "Google/Chrome Canary", false),
    ("Arc Beta", "Arc Beta/User Data", false),
    ("Arc Canary", "Arc Canary/User Data", false),
    ("Brave Beta", "BraveSoftware/Brave-Browser-Beta", false),
    (
        "Brave Nightly",
        "BraveSoftware/Brave-Browser-Nightly",
        false,
    ),
    ("Microsoft Edge Beta", "Microsoft Edge Beta", false),
    ("Microsoft Edge Canary", "Microsoft Edge Canary", false),
    ("Comet", "Comet", false),
    ("Aside", "Aside", false),
    ("Opera", "com.operasoftware.Opera", false),
    ("Opera Neon", "com.operasoftware.OperaNeon", false),
    ("Ego Lite", "Citro Labs/ego lite", false),
    ("Brave Origin", "BraveSoftware/Brave-Origin", false),
];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn committed_wal_expiry_and_domain_isolation() -> Result<(), Box<dyn std::error::Error>> {
        let temporary = tempfile::tempdir()?;
        let path = temporary.path().join("cookies.sqlite");
        let connection = Connection::open(&path)?;
        connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; CREATE TABLE moz_cookies(host TEXT,name TEXT,value TEXT,expiry INTEGER,originAttributes TEXT); INSERT INTO moz_cookies VALUES('.opencode.ai','auth','fixture',2000,''),('evilopencode.ai','auth','evil',2000,''),('.opencode.ai','old','expired',1,''),('.opencode.ai','auth','container',2000,'container=1');")?;
        let provenance = Provenance {
            browser: "fixture".into(),
            profile: temporary.path().into(),
        };
        let session = read_profile(
            &path,
            provenance.clone(),
            true,
            &["opencode.ai"],
            &["auth"],
            1000,
        )
        .expect("committed WAL session");
        assert_eq!(session.header, "auth=fixture");
        assert_eq!(session.provenance, provenance);
        assert!(matches!(
            read_profile(&path, provenance, true, &["opencode.ai"], &["auth"], 3000),
            Err(ImportError::Absent)
        ));
        assert!(!temporary.path().join("cookies.sqlite-journal").exists());
        Ok(())
    }
    #[test]
    fn off_and_manual_do_not_discover() {
        assert!(matches!(
            resolve(
                Some(&ProviderCookieSource::Off),
                Some("auth=fixture"),
                &[],
                &[],
                0
            ),
            Err(ImportError::Disabled)
        ));
        assert!(matches!(
            resolve(Some(&ProviderCookieSource::Manual), None, &[], &[], 0),
            Err(ImportError::InvalidManual)
        ));
        assert_eq!(
            resolve(
                Some(&ProviderCookieSource::Manual),
                Some("Cookie: auth=fixture"),
                &[],
                &[],
                0
            ),
            Ok("auth=fixture".into())
        );
        for header in [
            "",
            " ",
            "Cookie:",
            "cookie:  ",
            "CoOkIe:\t",
            "auth=x\r\nInjected: x",
            "Cookie:\nauth=x",
        ] {
            assert_eq!(
                resolve(
                    Some(&ProviderCookieSource::Manual),
                    Some(header),
                    &[],
                    &[],
                    0
                ),
                Err(ImportError::InvalidManual)
            );
        }
        for header in [
            " cookie: auth=fixture ",
            "CoOkIe: auth=fixture",
            "auth=fixture",
        ] {
            assert_eq!(
                resolve(
                    Some(&ProviderCookieSource::Manual),
                    Some(header),
                    &[],
                    &[],
                    0
                ),
                Ok("auth=fixture".into())
            );
        }
    }

    #[test]
    fn storage_key_cache_retries_transient_failures_but_keeps_denial_and_success() {
        let mut keys = StorageKeys::new();
        for error in [ImportError::Absent, ImportError::Database] {
            assert_eq!(
                cached_storage_key(&mut keys, "fixture", || Err(error.clone())),
                Err(error)
            );
            assert!(!keys.contains_key("fixture"));
        }
        assert!(
            cached_storage_key(&mut keys, "fixture", || Ok(zeroize::Zeroizing::new(
                [1; 16]
            )))
            .is_ok()
        );
        assert_eq!(
            *cached_storage_key(&mut keys, "fixture", || panic!("success must be cached"))
                .expect("cached key"),
            [1; 16]
        );
        assert_eq!(
            cached_storage_key(&mut keys, "denied", || Err(ImportError::Denied)),
            Err(ImportError::Denied)
        );
        assert_eq!(
            cached_storage_key(&mut keys, "denied", || panic!("denial must be sticky")),
            Err(ImportError::Denied)
        );
        keys.remove("denied");
        assert!(
            cached_storage_key(&mut keys, "denied", || Ok(zeroize::Zeroizing::new([2; 16])))
                .is_ok()
        );
    }
}

fn decrypt_chromium(
    encrypted: &[u8],
    key: &[u8; 16],
    host: &str,
    version: i64,
) -> Result<String, ImportError> {
    use cbc::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};
    use sha2::Digest;
    let payload = encrypted
        .strip_prefix(b"v10")
        .ok_or(ImportError::Unsupported)?;
    let plaintext = zeroize::Zeroizing::new(
        cbc::Decryptor::<aes::Aes128>::new(key.into(), (&[0x20; 16]).into())
            .decrypt_padded_vec_mut::<Pkcs7>(payload)
            .map_err(|_| ImportError::Database)?,
    );
    let value = if version >= 24 {
        let digest = sha2::Sha256::digest(host.as_bytes());
        plaintext
            .strip_prefix(digest.as_slice())
            .ok_or(ImportError::Database)?
    } else {
        &plaintext
    };
    String::from_utf8(value.to_vec()).map_err(|_| ImportError::Database)
}

#[cfg(target_os = "macos")]
fn lookup_safe_storage_key(browser: &str) -> Result<zeroize::Zeroizing<[u8; 16]>, ImportError> {
    use security_framework::item::{ItemClass, ItemSearchOptions, SearchResult};
    let password = lookup_storage_password(
        storage_labels(browser).iter().copied(),
        |service, account| {
            // Skip is per-query and never prompts. Not-found also includes protected items.
            let results = ItemSearchOptions::new()
                .class(ItemClass::generic_password())
                .service(service)
                .account(account)
                .load_data(true)
                .skip_authenticated_items(true)
                .search()
                .map_err(|error| error.code())?;
            match results.into_iter().next() {
                Some(SearchResult::Data(data)) => Ok(data),
                _ => Err(-25300),
            }
        },
    )?;
    let mut key = zeroize::Zeroizing::new([0; 16]);
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(&password, b"saltysalt", 1003, key.as_mut());
    Ok(key)
}

#[cfg(any(target_os = "macos", test))]
fn lookup_storage_password<'a>(
    labels: impl IntoIterator<Item = (&'a str, &'a str)>,
    mut search: impl FnMut(&str, &str) -> Result<Vec<u8>, i32>,
) -> Result<zeroize::Zeroizing<Vec<u8>>, ImportError> {
    for (service, account) in labels {
        match search(service, account) {
            Ok(password) => return Ok(zeroize::Zeroizing::new(password)),
            Err(-25300) => continue,
            Err(-25308 | -25293 | -128) => return Err(ImportError::Denied),
            Err(_) => return Err(ImportError::Database),
        }
    }
    Err(ImportError::UnavailableWithoutInteraction)
}

#[cfg(test)]
#[test]
fn noninteractive_storage_lookup_preserves_denial_and_missing_ambiguity() {
    let labels = [("first", "account"), ("alias", "account")];
    assert_eq!(
        lookup_storage_password(labels, |_, _| Err(-25300)),
        Err(ImportError::UnavailableWithoutInteraction)
    );
    for status in [-25308, -25293, -128] {
        let mut calls = 0;
        assert_eq!(
            lookup_storage_password(labels, |_, _| {
                calls += 1;
                Err(status)
            }),
            Err(ImportError::Denied)
        );
        assert_eq!(calls, 1);
    }
    assert_eq!(
        lookup_storage_password(labels, |_, _| Err(-1)),
        Err(ImportError::Database)
    );
    let password = lookup_storage_password(labels, |service, _| {
        if service == "first" {
            Err(-25300)
        } else {
            Ok(b"fixture".to_vec())
        }
    })
    .expect("noninteractive alias");
    assert_eq!(password.as_slice(), b"fixture");
}

#[cfg(not(target_os = "macos"))]
fn lookup_safe_storage_key(_: &str) -> Result<zeroize::Zeroizing<[u8; 16]>, ImportError> {
    Err(ImportError::Unsupported)
}

fn gecko_channel_matches(path: &Path, browser: &str) -> bool {
    if !browser.starts_with("Firefox") {
        return true;
    }
    let value = |text: &str, name: &str| {
        text.lines().find_map(|line| {
            line.strip_prefix(&format!("{name}="))
                .map(|value| value.trim().to_owned())
        })
    };
    let compatibility = std::fs::read_to_string(path.join("compatibility.ini")).unwrap_or_default();
    let mut candidates = Vec::new();
    if let Some(directory) = value(&compatibility, "LastAppDir")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        && let Some(parent) = directory.parent()
    {
        candidates.push(parent.join("application.ini"));
    }
    if let Some(directory) = value(&compatibility, "LastPlatformDir")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        candidates.push(directory.join("application.ini"));
    }
    let channel = candidates.into_iter().find_map(|path| {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| value(&text, "RemotingName"))
    });
    match browser {
        "Firefox" => channel
            .as_deref()
            .is_none_or(|channel| channel == "firefox" || channel == "firefox-esr"),
        "Firefox Beta" => channel.as_deref() == Some("firefox-beta"),
        "Firefox Developer Edition" => channel.as_deref() == Some("firefox-dev"),
        "Firefox Nightly" => channel.as_deref() == Some("firefox-nightly"),
        _ => false,
    }
}

fn safari_paths(home: &Path, failures: &mut Vec<(Provenance, ImportError)>) -> Vec<PathBuf> {
    let mut paths = vec![
        home.join("Library/Cookies/Cookies.binarycookies"),
        home.join("Library/Containers/com.apple.Safari/Data/Library/Cookies/Cookies.binarycookies"),
    ];
    fn visit(
        root: PathBuf,
        paths: &mut Vec<PathBuf>,
        failures: &mut Vec<(Provenance, ImportError)>,
    ) {
        match std::fs::read_dir(&root) {
            Ok(entries) => {
                for entry in entries {
                    match entry {
                        Ok(entry) => {
                            if entry.file_name().to_string_lossy().starts_with('.') {
                                continue;
                            }
                            match entry.file_type() {
                                Ok(kind) if kind.is_dir() => visit(entry.path(), paths, failures),
                                Ok(kind)
                                    if kind.is_file()
                                        && entry.file_name() == "Cookies.binarycookies" =>
                                {
                                    paths.push(entry.path())
                                }
                                Ok(_) => {}
                                Err(error) => failures.push((
                                    Provenance {
                                        browser: "Safari".into(),
                                        profile: entry.path(),
                                    },
                                    io_error(error),
                                )),
                            }
                        }
                        Err(error) => failures.push((
                            Provenance {
                                browser: "Safari".into(),
                                profile: root.clone(),
                            },
                            io_error(error),
                        )),
                    }
                }
            }
            Err(error) => failures.push((
                Provenance {
                    browser: "Safari".into(),
                    profile: root,
                },
                io_error(error),
            )),
        }
    }
    for root in [
        "Library/Containers/com.apple.Safari/Data/Library/WebKit/WebsiteDataStore",
        "Library/WebKit/WebsiteDataStore",
    ] {
        visit(home.join(root), &mut paths, failures);
    }
    paths
}

pub fn parse_safari(
    bytes: &[u8],
    provenance: Provenance,
    domains: &[&str],
    names: &[&str],
    now: i64,
) -> Result<Session, ImportError> {
    fn number(bytes: &[u8], offset: usize, big: bool) -> Result<usize, ImportError> {
        let value: [u8; 4] = bytes
            .get(offset..offset.checked_add(4).ok_or(ImportError::Database)?)
            .ok_or(ImportError::Database)?
            .try_into()
            .map_err(|_| ImportError::Database)?;
        Ok(if big {
            u32::from_be_bytes(value)
        } else {
            u32::from_le_bytes(value)
        } as usize)
    }
    if bytes.get(..4) != Some(b"cook") {
        return Err(ImportError::Database);
    }
    let count = number(bytes, 4, true)?;
    if count > bytes.len().saturating_sub(8) / 4 {
        return Err(ImportError::Database);
    }
    let mut offset = 8 + count * 4;
    let mut cookies = Vec::new();
    let mut has_session = false;
    for index in 0..count {
        let length = number(bytes, 8 + index * 4, true)?;
        let end = offset.checked_add(length).ok_or(ImportError::Database)?;
        let page = bytes.get(offset..end).ok_or(ImportError::Database)?;
        offset = end;
        let records = number(page, 4, false)?;
        if records > page.len().saturating_sub(8) / 4 {
            return Err(ImportError::Database);
        }
        for index in 0..records {
            let start = number(page, 8 + index * 4, false)?;
            let length = number(page, start, false)?;
            let record = page
                .get(start..start.checked_add(length).ok_or(ImportError::Database)?)
                .filter(|record| record.len() >= 56)
                .ok_or(ImportError::Database)?;
            let string = |field| -> Result<&str, ImportError> {
                let start = number(record, field, false)?;
                let text = record.get(start..).ok_or(ImportError::Database)?;
                let end = text
                    .iter()
                    .position(|byte| *byte == 0)
                    .unwrap_or(text.len());
                std::str::from_utf8(text.get(..end).ok_or(ImportError::Database)?)
                    .map_err(|_| ImportError::Database)
            };
            let domain = string(16)?.trim_start_matches('.');
            let name = string(20)?;
            let value = string(28)?;
            let expiry = f64::from_le_bytes(
                record
                    .get(40..48)
                    .ok_or(ImportError::Database)?
                    .try_into()
                    .map_err(|_| ImportError::Database)?,
            );
            if !expiry.is_finite() {
                return Err(ImportError::Database);
            }
            if expiry > 0.0 && expiry + 978307200.0 <= now as f64 {
                continue;
            }
            if !domains
                .iter()
                .any(|allowed| domain == *allowed || domain.ends_with(&format!(".{allowed}")))
            {
                continue;
            }
            if name.is_empty()
                || name.contains(['\r', '\n', ';', '='])
                || value.is_empty()
                || value.contains(['\r', '\n', ';'])
            {
                continue;
            }
            has_session |= names.contains(&name);
            cookies.push(format!("{name}={value}"));
        }
    }
    if !has_session {
        return Err(ImportError::Absent);
    }
    Ok(Session {
        provenance,
        header: cookies.join("; "),
    })
}

#[cfg(target_os = "macos")]
fn storage_labels(browser: &str) -> &'static [(&'static str, &'static str)] {
    match browser {
        "Chrome" => &[("Chrome Safe Storage", "Chrome")],
        "Microsoft Edge" => &[("Microsoft Edge Safe Storage", "Microsoft Edge")],
        "Brave" => &[("Brave Safe Storage", "Brave")],
        "Arc" => &[("Arc Safe Storage", "Arc")],
        "Dia" => &[("Dia Safe Storage", "Dia")],
        "ChatGPT Atlas" => &[
            ("ChatGPT Atlas Safe Storage", "ChatGPT Atlas"),
            ("ChatGPT Atlas Safe Storage", "com.openai.atlas"),
            ("com.openai.atlas Safe Storage", "com.openai.atlas"),
        ],
        "Chromium" => &[("Chromium Safe Storage", "Chromium")],
        "Helium" => &[
            ("Helium Storage Key", "Helium"),
            ("Helium Safe Storage", "Helium"),
            ("net.imput.helium Safe Storage", "net.imput.helium"),
        ],
        "Vivaldi" => &[("Vivaldi Safe Storage", "Vivaldi")],
        "Yandex Browser" => &[("Yandex Safe Storage", "Yandex")],
        "Arc Beta" => &[("Arc Safe Storage", "Arc Beta")],
        "Arc Canary" => &[("Arc Safe Storage", "Arc Canary")],
        "Comet" => &[("Comet Safe Storage", "Comet")],
        "Aside" => &[("Aside Safe Storage", "Aside")],
        "Opera" => &[("Opera Safe Storage", "Opera")],
        "Opera Neon" => &[("Opera Safe Storage", "Opera")],
        "Ego Lite" => &[("ego safe storage", "ego")],
        "Claude desktop app" => &[("Claude Safe Storage", "Claude Key")],
        "Brave Origin" => &[("Brave Safe Storage", "Brave")],
        _ => &[
            ("Chrome Safe Storage", "Chrome"),
            ("Chromium Safe Storage", "Chromium"),
            ("Brave Safe Storage", "Brave"),
            ("Arc Safe Storage", "Arc"),
            ("Arc Safe Storage", "Arc Beta"),
            ("Arc Safe Storage", "Arc Canary"),
            ("ChatGPT Atlas Safe Storage", "ChatGPT Atlas"),
            ("ChatGPT Atlas Safe Storage", "com.openai.atlas"),
            ("com.openai.atlas Safe Storage", "com.openai.atlas"),
            ("Helium Storage Key", "Helium"),
            ("Helium Safe Storage", "Helium"),
            ("net.imput.helium Safe Storage", "net.imput.helium"),
            ("Microsoft Edge Safe Storage", "Microsoft Edge"),
            ("Vivaldi Safe Storage", "Vivaldi"),
            ("Yandex Safe Storage", "Yandex"),
            ("Dia Safe Storage", "Dia"),
            ("Comet Safe Storage", "Comet"),
            ("Aside Safe Storage", "Aside"),
            ("Opera Safe Storage", "Opera"),
            ("ego safe storage", "ego"),
        ],
    }
}

type StorageKeys =
    std::collections::HashMap<String, Result<zeroize::Zeroizing<[u8; 16]>, ImportError>>;
static STORAGE_KEYS: std::sync::LazyLock<std::sync::Mutex<StorageKeys>> =
    std::sync::LazyLock::new(Default::default);

fn safe_storage_key(browser: &str) -> Result<zeroize::Zeroizing<[u8; 16]>, ImportError> {
    let mut keys = STORAGE_KEYS.lock().map_err(|_| ImportError::Database)?;
    cached_storage_key(&mut keys, browser, || lookup_safe_storage_key(browser))
}

fn cached_storage_key(
    keys: &mut StorageKeys,
    browser: &str,
    lookup: impl FnOnce() -> Result<zeroize::Zeroizing<[u8; 16]>, ImportError>,
) -> Result<zeroize::Zeroizing<[u8; 16]>, ImportError> {
    if let Some(result) = keys.get(browser) {
        return result.clone();
    }
    let result = lookup();
    if result.is_ok() || matches!(result, Err(ImportError::Denied)) {
        keys.insert(browser.to_owned(), result.clone());
    }
    result
}

/// Explicit credential changes can reset one browser's successful or denied lookup.
/// A denial is otherwise sticky, so another profile cannot retry authorization.
pub fn invalidate_browser_credentials(browser: &str) -> Result<(), ImportError> {
    STORAGE_KEYS
        .lock()
        .map_err(|_| ImportError::Database)?
        .remove(browser);
    Ok(())
}

/// Provider-owned cache. Account scope and profile identity are never interchangeable.
/// Callers supply the earliest cookie expiry and conditionally invalidate the exact
/// entry used by a failed request, preserving newer imports and other accounts.
#[derive(Default)]
pub struct SessionCache {
    entries: std::collections::HashMap<(String, String, Provenance), (u64, i64, Session)>,
    revision: u64,
}
impl SessionCache {
    pub fn store(
        &mut self,
        provider: &str,
        account: &str,
        session: Session,
        expires_at: i64,
    ) -> u64 {
        self.revision = self.revision.saturating_add(1);
        self.entries.insert(
            (provider.into(), account.into(), session.provenance.clone()),
            (self.revision, expires_at, session),
        );
        self.revision
    }
    pub fn load(
        &self,
        provider: &str,
        account: &str,
        provenance: &Provenance,
        now: i64,
    ) -> Option<(u64, &Session)> {
        self.entries
            .get(&(provider.into(), account.into(), provenance.clone()))
            .filter(|(_, expiry, _)| *expiry > now)
            .map(|(revision, _, session)| (*revision, session))
    }
    pub fn invalidate(
        &mut self,
        provider: &str,
        account: &str,
        provenance: &Provenance,
        expected_revision: u64,
    ) -> bool {
        let key = (provider.into(), account.into(), provenance.clone());
        if self
            .entries
            .get(&key)
            .is_some_and(|(revision, _, _)| *revision == expected_revision)
        {
            self.entries.remove(&key);
            true
        } else {
            false
        }
    }
    pub fn clear_scope(&mut self, provider: &str, account: &str) {
        self.entries
            .retain(|(entry_provider, entry_account, _), _| {
                entry_provider != provider || entry_account != account
            });
    }
}

#[cfg(test)]
mod format_tests {
    use super::*;
    fn provenance(profile: &str) -> Provenance {
        Provenance {
            browser: "fixture".into(),
            profile: profile.into(),
        }
    }
    #[test]
    fn openssl_encrypted_fixtures_and_domain_binding() {
        fn decode(text: &str) -> Vec<u8> {
            text.as_bytes()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| {
                    u8::from_str_radix(std::str::from_utf8(pair).expect("hex"), 16).expect("hex")
                })
                .collect()
        }
        let key: [u8; 16] = decode("5d84e88b8d2628e23102b464d77a5bbd")
            .try_into()
            .expect("key");
        let legacy = decode("76313030257076efa3a02cc9d30737956092ba");
        let modern = decode(
            "763130328f7011a4fe051d1f4a463200e7af1e570fd4e2706f76f6557ed67399f1474d4a4ddcef222a653b4f180d7982ad6eaa",
        );
        assert_eq!(
            decrypt_chromium(&legacy, &key, ".opencode.ai", 23),
            Ok("fixture-session".into())
        );
        assert_eq!(
            decrypt_chromium(&modern, &key, ".opencode.ai", 24),
            Ok("fixture-session".into())
        );
        assert_eq!(
            decrypt_chromium(&modern, &key, "evil.ai", 24),
            Err(ImportError::Database)
        );
        assert_eq!(
            decrypt_chromium(b"v20unsupported", &key, ".opencode.ai", 24),
            Err(ImportError::Unsupported)
        );
        assert_eq!(
            decrypt_chromium(&modern, &[0; 16], ".opencode.ai", 24),
            Err(ImportError::Database)
        );
    }
    #[test]
    fn encrypted_sqlite_uses_browser_scoped_key() -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("Cookies");
        let connection = Connection::open(&path)?;
        connection.execute_batch("CREATE TABLE meta(key TEXT,value TEXT); INSERT INTO meta VALUES('version','24'); CREATE TABLE cookies(host_key TEXT,name TEXT,value TEXT,expires_utc INTEGER,encrypted_value BLOB); INSERT INTO cookies VALUES('.opencode.ai','auth','',0,X'763130328f7011a4fe051d1f4a463200e7af1e570fd4e2706f76f6557ed67399f1474d4a4ddcef222a653b4f180d7982ad6eaa');")?;
        let browser = "encrypted-sqlite-fixture";
        let mut key = [0u8; 16];
        pbkdf2::pbkdf2_hmac::<sha1::Sha1>(b"fixture-password", b"saltysalt", 1003, &mut key);
        STORAGE_KEYS
            .lock()
            .expect("cache")
            .insert(browser.into(), Ok(zeroize::Zeroizing::new(key)));
        let provenance = Provenance {
            browser: browser.into(),
            profile: directory.path().into(),
        };
        let session = read_profile(&path, provenance, false, &["opencode.ai"], &["auth"], 1000)
            .expect("encrypted database");
        assert_eq!(session.header, "auth=fixture-session");
        invalidate_browser_credentials(browser).expect("invalidate");
        assert!(!STORAGE_KEYS.lock().expect("cache").contains_key(browser));
        Ok(())
    }

    #[test]
    fn binary_cookie_fixture_expiry_and_truncation() {
        let mut record = vec![0u8; 56];
        for (field, text) in [
            (16, ".opencode.ai"),
            (20, "auth"),
            (24, "/"),
            (28, "fixture"),
        ] {
            let offset = (record.len() as u32).to_le_bytes();
            record[field..field + 4].copy_from_slice(&offset);
            record.extend_from_slice(text.as_bytes());
            record.push(0);
        }
        let length = record.len() as u32;
        record[..4].copy_from_slice(&length.to_le_bytes());
        record[40..48].copy_from_slice(&1000f64.to_le_bytes());
        let mut page = vec![0, 0, 1, 0];
        page.extend_from_slice(&1u32.to_le_bytes());
        page.extend_from_slice(&16u32.to_le_bytes());
        page.extend_from_slice(&0u32.to_le_bytes());
        page.extend_from_slice(&record);
        let mut bytes = b"cook".to_vec();
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(&(page.len() as u32).to_be_bytes());
        bytes.extend_from_slice(&page);
        let session = parse_safari(
            &bytes,
            provenance("Safari"),
            &["opencode.ai"],
            &["auth"],
            978307200,
        )
        .expect("fixture");
        assert_eq!(session.header, "auth=fixture");
        assert!(matches!(
            parse_safari(
                &bytes,
                provenance("Safari"),
                &["opencode.ai"],
                &["auth"],
                978308200
            ),
            Err(ImportError::Absent)
        ));
        for length in 0..bytes.len() {
            assert!(
                parse_safari(
                    &bytes[..length],
                    provenance("Safari"),
                    &["opencode.ai"],
                    &["auth"],
                    0
                )
                .is_err()
            );
        }
    }
    #[test]
    fn scoped_cache_keeps_other_accounts_and_newer_sessions() {
        let mut cache = SessionCache::default();
        let session = || Session {
            provenance: provenance("Default"),
            header: "auth=fixture".into(),
        };
        let old = cache.store("opencode", "one", session(), 200);
        let current = cache.store("opencode", "one", session(), 200);
        cache.store("opencode", "two", session(), 200);
        assert!(!cache.invalidate("opencode", "one", &provenance("Default"), old));
        assert!(cache.invalidate("opencode", "one", &provenance("Default"), current));
        assert!(
            cache
                .load("opencode", "two", &provenance("Default"), 100)
                .is_some()
        );
        assert!(
            cache
                .load("opencode", "two", &provenance("Default"), 200)
                .is_none()
        );
        assert!(
            cache
                .load("opencode", "two", &provenance("Profile 1"), 100)
                .is_none()
        );
    }
}
