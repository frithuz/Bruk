//! Window identity belongs to the current surface, including in multi-window headless tests.

use factory_config::profile::Profile;
use factory_types::Channel;

use crate::state::active_profile;

fn label(profile: Option<&Profile>) -> String {
    let Some(profile) = profile else {
        return Channel::Release.name().to_owned();
    };
    let app = profile.channel().name();
    match profile.name() {
        Some(id) if profile.is_fresh() => format!("{app} · Session {}", &id[..8]),
        Some(name) => format!("{app} · {name}"),
        None => app.to_owned(),
    }
}

/// Whether this surface keeps all its Bruk secrets in memory.
pub fn uses_memory_secrets() -> bool {
    crate::secrets::secrets().with_untracked(|secrets| secrets.secret_store.is_memory())
}

pub fn profile_title() -> String {
    label(active_profile().as_ref())
}

pub fn window_title(title: &str) -> String {
    let profile = active_profile();
    if profile
        .as_ref()
        .is_some_and(|p| p.channel() == Channel::Dev)
    {
        format!("{title} — {}", label(profile.as_ref()))
    } else {
        title.to_owned()
    }
}

// Use the full id for routing. A click delivered by macOS to another process of the
// same bundle must never select a request with the same local id in that window.
fn notification_prefix(profile: Option<&Profile>) -> String {
    profile
        .and_then(Profile::name)
        .map(|name| format!("dev/{name}/"))
        .unwrap_or_default()
}

pub(crate) fn identify(notification: &mut nsh_core::notifications::Notification) {
    let profile = active_profile();
    notification
        .id
        .insert_str(0, &notification_prefix(profile.as_ref()));
    notification.title = window_title(&notification.title);
}

pub(crate) fn close_notification(id: impl AsRef<str>) {
    let prefix = notification_prefix(active_profile().as_ref());
    nsh_core::element::close_notification(format!("{prefix}{}", id.as_ref()));
}

pub fn pressed_notification(id: &str) -> Option<&str> {
    id.strip_prefix(&notification_prefix(active_profile().as_ref()))
        .filter(|id| !id.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_config::profile::Launch;
    use nsh_core::notifications::Notification;

    #[test]
    fn windows_and_notification_ids_follow_each_profile() {
        let temp = tempfile::tempdir().unwrap();
        let mut ids = Vec::new();
        for name in [Some("Editor"), Some("Test run"), None, None] {
            let launch = Launch::isolated_dev(temp.path(), name).unwrap();
            let profile = launch.profile();
            let title = label(profile);
            assert!(title.starts_with("Bruk Dev · "));
            assert!(title.contains(name.unwrap_or("Session")));
            let id = format!("{}request", notification_prefix(profile));
            assert!(!ids.contains(&id));
            ids.push(id);
        }
        let release = Notification::new("request", "Message", "");
        assert_eq!(notification_prefix(None), "");
        assert_eq!(label(None), "Bruk");
        assert!(ids.iter().all(|id| id != &release.id));
    }
}
