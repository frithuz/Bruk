//! The accent and color scheme can stay the same when Increase
//! Contrast changes. Resolve the palette again on that notification.
use futures::{StreamExt, channel::mpsc};
use nsh_core::prelude::*;
use objc2::{AnyThread, DefinedClass, define_class, msg_send, rc::Retained, sel};
use objc2_app_kit::{NSWorkspace, NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification};
use objc2_foundation::{NSNotification, NSObject};

#[derive(Default, PartialEq)]
struct Increased(bool);

pub(super) fn increased() -> bool {
    global::<Increased>().with(|mode| mode.0)
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "BrukContrastObserver"]
    #[ivars = mpsc::UnboundedSender<()>]
    struct Observer;
    impl Observer {
        #[unsafe(method(displayOptionsChanged:))]
        fn changed(&self, _notification: &NSNotification) {
            let _ = self.ivars().unbounded_send(());
        }
    }
);

pub(super) fn watch() {
    let (sender, mut changes) = mpsc::unbounded();
    let workspace = NSWorkspace::sharedWorkspace();
    let center = workspace.notificationCenter();
    let allocated = Observer::alloc().set_ivars(sender);
    // SAFETY: NSObject's designated initializer. The selector takes
    // one notification and the observer lives through its removal.
    unsafe {
        let observer: Retained<Observer> = msg_send![super(allocated), init];
        center.addObserver_selector_name_object(
            &observer,
            sel!(displayOptionsChanged:),
            Some(NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification),
            None,
        );
        cleanup(move || center.removeObserver(&observer));
    }
    // Only the engine thread touches the signal.
    let mode = global::<Increased>();
    mode.set(Increased(
        workspace.accessibilityDisplayShouldIncreaseContrast(),
    ));
    spawn(async move {
        while changes.next().await.is_some() {
            mode.set(Increased(
                workspace.accessibilityDisplayShouldIncreaseContrast(),
            ));
        }
    });
}
