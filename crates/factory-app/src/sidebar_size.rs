//! Follow System Settings › Appearance › Sidebar icon size for the lifetime of the app.

use std::ffi::c_void;

use factory_ui_kit::sidebar::SidebarSize;
use futures::{StreamExt, channel::mpsc};
use nsh_core::prelude::*;
use objc2::{AnyThread, DefinedClass, define_class, msg_send, rc::Retained, runtime::AnyObject};
use objc2_foundation::{
    NSKeyValueObservingOptions, NSObject, NSObjectNSKeyValueObserverRegistration, NSString,
    NSUserDefaults, ns_string,
};

// The global default behind NSTableView's effectiveRowSizeStyle. Bruk draws its own rows.
fn key() -> &'static NSString {
    ns_string!("NSTableViewDefaultSizeMode")
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "BrukSidebarSizeObserver"]
    #[ivars = mpsc::UnboundedSender<()>]
    struct Observer;

    impl Observer {
        // KVO can call on another thread. Only the Native Shell engine touches the UI signal.
        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn changed(
            &self,
            _key: Option<&NSString>,
            _object: Option<&AnyObject>,
            _change: Option<&AnyObject>,
            _context: *mut c_void,
        ) {
            let _ = self.ivars().unbounded_send(());
        }
    }
);

fn refresh(defaults: &NSUserDefaults) {
    let size = match defaults.integerForKey(key()) {
        1 => SidebarSize::Small,
        3 => SidebarSize::Large,
        _ => SidebarSize::Medium,
    };
    let current = global::<SidebarSize>();
    if current.get_untracked() != size {
        current.set(size);
    }
}

pub(super) fn watch() {
    observe(NSUserDefaults::standardUserDefaults());
}

fn observe(defaults: Retained<NSUserDefaults>) {
    let (sender, mut changes) = mpsc::unbounded();
    let observer = Observer::alloc().set_ivars(sender);
    // SAFETY: NSObject's designated initializer.
    let observer: Retained<Observer> = unsafe { msg_send![super(observer), init] };
    // Observe this key directly, since NSUserDefaultsDidChangeNotification only covers
    // changes made in this process. Register before the initial read so we cannot miss a change.
    // SAFETY: Observer handles the KVO callback above and stays alive until removal.
    unsafe {
        defaults.addObserver_forKeyPath_options_context(
            &observer,
            key(),
            NSKeyValueObservingOptions::empty(),
            std::ptr::null_mut(),
        );
    }
    refresh(&defaults);
    let observed = defaults.clone();
    cleanup(move || {
        // SAFETY: Remove the single registration on the same defaults before dropping observer.
        unsafe { observed.removeObserver_forKeyPath(&observer, key()) };
    });
    spawn(async move {
        while changes.next().await.is_some() {
            refresh(&defaults);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[component]
    fn SidebarFixture() -> impl IntoElement {
        // Only the test suite's own domain is written, never the user's global setting.
        let suite = NSString::from_str(&format!("bruk.sidebar.test.{}", std::process::id()));
        let defaults =
            NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&suite)).unwrap();
        defaults.setInteger_forKey(1, key());
        observe(defaults.clone());
        let local = defaults.clone();
        cleanup(move || local.removeObjectForKey(key()));
        nsh_core::element::on_host_event("change", move |value| {
            defaults.setInteger_forKey(value.as_i64().unwrap() as isize, key());
        });
        text(|| format!("{:?}", global::<SidebarSize>().get()))
    }

    #[test]
    fn reads_the_initial_size_and_follows_defaults_changes() {
        let config = nsh_engine::EngineConfig::new(nsh_testing::windowed_root::<SidebarFixture>());
        let mut app = nsh_testing::Headless::start(config).unwrap();
        app.wait_for("Small").unwrap();
        for (mode, size) in [(3, "Large"), (2, "Medium"), (1, "Small"), (99, "Medium")] {
            app.send_host_event("change", mode.into()).unwrap();
            app.wait_for(size).unwrap();
        }
    }
}
