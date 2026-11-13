#[cfg(target_os = "macos")]
use crate::app::APP_ID;

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn init_notifications() {
    #[cfg(target_os = "macos")]
    {
        if let Err(error) = notify_rust::set_application(APP_ID) {
            log::error!("Failed to set notification application: {error}");
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn post_limit_notification(title: &str, body: &str) -> anyhow::Result<()> {
    notify_rust::Notification::new()
        .summary(title)
        .body(body)
        .show()?;
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(crate) fn init_notifications() {}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub(crate) fn post_limit_notification(title: &str, body: &str) -> anyhow::Result<()> {
    anyhow::bail!("Limit notifications are unsupported on this platform ({title}: {body})")
}

#[cfg(all(test, not(any(target_os = "macos", target_os = "windows"))))]
mod tests {
    #[test]
    fn unsupported_delivery_is_not_reported_as_success() {
        assert!(super::post_limit_notification("limit low", "5% remaining").is_err());
    }
}
