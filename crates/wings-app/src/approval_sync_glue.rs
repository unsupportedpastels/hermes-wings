//! Sends approval receipts when the live projection mounts approval cards.
use wings_protocol::core::approval_sync::ApprovalSync;
use wings_protocol::core::{Client, Tab};

thread_local! {
    /// Receipts sent by this process's single protocol client, which every window
    /// shares on the UI thread.
    static RECEIPTS: ApprovalSync = ApprovalSync::default();
}

/// Acknowledges `tab`'s newly mounted approval cards; returns the number of receipts sent.
pub(crate) fn ack_mounted(client: &Client, tab: &Tab) -> usize {
    RECEIPTS.with(|sync| client.ack_mounted_approvals(tab, sync))
}

#[cfg(test)]
#[path = "approval_sync_glue_tests.rs"]
mod tests;
