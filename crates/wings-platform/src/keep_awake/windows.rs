//! Windows keep-awake: `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)`, matching
//! Hermes Desktop's `prevent-app-suspension` blocker. The state belongs to the calling thread,
//! so start and stop both run on the UI thread that owns the controller. Platform-only.

const ES_CONTINUOUS: u32 = 0x8000_0000;
#[cfg(not(test))]
const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;

#[link(name = "kernel32")]
// SAFETY: Declaration matches the standard Win32 kernel32 `SetThreadExecutionState` ABI.
unsafe extern "system" {
    fn SetThreadExecutionState(es_flags: u32) -> u32;
}

#[derive(Default)]
pub(super) struct ExecutionState {
    held: bool,
}

impl super::PowerBlocker for ExecutionState {
    fn start(&mut self) -> bool {
        #[cfg(test)]
        panic!("real SetThreadExecutionState reached in a test; use RecordingBlocker");
        #[cfg(not(test))]
        {
            if crate::real_web_view_denied() {
                return false;
            }
            if !self.held {
                let flags = ES_CONTINUOUS | ES_SYSTEM_REQUIRED;
                // SAFETY: plain Win32 call with documented flag values; 0 means failure.
                let prev = unsafe { SetThreadExecutionState(flags) };
                self.held = prev != 0;
            }
            self.held
        }
    }

    fn stop(&mut self) {
        if self.held {
            // SAFETY: clears the system-required flag this thread set.
            unsafe {
                SetThreadExecutionState(ES_CONTINUOUS);
            }
            self.held = false;
        }
    }
}

impl Drop for ExecutionState {
    fn drop(&mut self) {
        super::PowerBlocker::stop(self);
    }
}
