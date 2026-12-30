use std::{ptr::NonNull, sync::mpsc::Sender};

use block2::RcBlock;
use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_app_kit::{NSWorkspace, NSWorkspaceDidWakeNotification};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSObjectProtocol};

use crate::gmail::Request;

pub struct WakeObserver {
    center: Retained<NSNotificationCenter>,
    token: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl WakeObserver {
    pub fn new(requests: Sender<Request>) -> Self {
        let center = NSWorkspace::sharedWorkspace().notificationCenter();
        let callback = RcBlock::new(move |_: NonNull<NSNotification>| {
            let _ = requests.send(Request::MacWoke);
        });
        // The callback only sends to the worker, so delivery is safe on the posting thread.
        let token = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceDidWakeNotification),
                None,
                None,
                &callback,
            )
        };
        Self { center, token }
    }
}

impl Drop for WakeObserver {
    fn drop(&mut self) {
        // The token was registered with this same notification center.
        unsafe { self.center.removeObserver((&*self.token).as_ref()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwards_a_workspace_wake_to_the_sync_worker() {
        let (send, receive) = std::sync::mpsc::channel();
        let observer = WakeObserver::new(send);
        // Post only inside the test process. This does not put the Mac to sleep.
        unsafe {
            observer
                .center
                .postNotificationName_object(NSWorkspaceDidWakeNotification, None)
        };
        assert!(matches!(receive.try_recv(), Ok(Request::MacWoke)));
    }
}
