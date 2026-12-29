//! A click on Stop that the gateway may not have got. As on Desktop (`api/pending-stops.ts`) it is
//! kept in memory only and sent again after a reconnect, but never to a later run: the chat must
//! still show the same run at work.
use super::*;

pub(in crate::core) struct StopClick {
    generation: u64,
    admission: String,
    /// Waiting messages stay where they are. Resuming the queue ends that.
    hold: bool,
}

impl Tab {
    /// Whether Stop was pressed and waits for the connection.
    pub fn stop_waits(&self) -> bool {
        self.stop_click.is_some() && self.chat.busy
    }

    pub(super) fn keep_stop(&mut self) {
        self.stop_click = Some(StopClick {
            generation: self.chat.generation,
            admission: self.chat.admission.clone(),
            hold: true,
        });
    }

    /// The user lets the queue go on, and a kept Stop may not hold it again.
    pub(super) fn release_stop_hold(&mut self) {
        self.queue.parked = false;
        if let Some(click) = &mut self.stop_click {
            click.hold = false;
        }
    }

    /// The gateway answered a Stop. Only a lost answer keeps the click.
    pub(super) fn stop_answered(&mut self, error: Option<&str>) {
        let lost = |e: &str| queue::delivery::is_unconfirmed(e) || e.contains("runtime_draining");
        if !error.is_some_and(lost) {
            self.stop_click = None;
        }
    }
}

impl Client {
    pub fn stop(&mut self) {
        self.clear_held_enter();
        if self.return_opening_input() {
            self.unsent_rev += 1;
            return;
        }
        if !self.chat.busy && self.cancel_upload() {
            return;
        }
        if self.chat.busy {
            self.chat.tool_progress.interrupt();
            self.keep_stop();
            // Offline too, nothing that waits may start by itself afterwards.
            if self.queue.should_park_on_stop(self.chat.hold_supported) {
                self.queue.parked = true;
            }
        }
        self.stop_run(Some(true));
    }

    /// Sends a kept Stop again if the run it was meant for still works.
    pub(super) fn resend_stop(&mut self) {
        let Some(click) = &self.stop_click else {
            return;
        };
        let same = click.generation == self.chat.generation
            && (click.admission.is_empty() || click.admission == self.chat.admission);
        if !self.chat.busy || !same {
            self.stop_click = None;
            return;
        }
        let hold = click.hold;
        self.stop_run(Some(hold));
    }
}
