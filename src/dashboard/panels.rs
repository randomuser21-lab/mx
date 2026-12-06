//! The panel-plugin helper thread.
//!
//! This is the same shape as [`super::refresh::RefreshThread`]: the dashboard
//! asks for a refresh and keeps drawing the panels it already has until the
//! answer arrives. The cache and the per-plugin interval are unchanged, so the
//! visible behaviour is identical — a panel is still run at most once per
//! interval, and a plugin that is not due is never re-forked. The only
//! difference is *where* `run_panel` runs: on this thread, never on the paint
//! path.

use crate::tui::App;
use std::path::PathBuf;

/// What the UI asks the panel helper to do.
struct PanelMsg;

/// The panel helper: one thread that owns the [`crate::plugin::PanelCache`] and
/// runs the panel plugins, so the draw loop never blocks on one that hangs.
pub(super) struct PanelThread {
    request_tx: Option<std::sync::mpsc::Sender<PanelMsg>>,
    result_rx: std::sync::mpsc::Receiver<Vec<crate::plugin::PanelData>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl PanelThread {
    pub(super) fn start(root: PathBuf, plugins: crate::plugin::Registry) -> Self {
        let (request_tx, request_rx) = std::sync::mpsc::channel::<PanelMsg>();
        let (result_tx, result_rx) = std::sync::mpsc::channel::<Vec<crate::plugin::PanelData>>();
        let handle = std::thread::spawn(move || {
            let mut panels = crate::plugin::PanelCache::default();
            while request_rx.recv().is_ok() {
                panels.refresh(&root, &plugins);
                // Send the cache back so the loop can absorb it. A send error
                // means the dashboard is gone: stop.
                if result_tx.send(panels.data().to_vec()).is_err() {
                    break;
                }
                // Coalesce whatever piled up while this refresh ran: a request
                // already superseded by a newer one is dropped here, so a slow
                // panel never builds a backlog the loop has to drain.
                while request_rx.try_recv().is_ok() {}
            }
        });
        Self {
            request_tx: Some(request_tx),
            result_rx,
            handle: Some(handle),
        }
    }

    /// Ask for a refresh. The helper coalesces, so this never blocks.
    pub(super) fn request(&self) {
        let _ = self.request_tx.as_ref().map(|tx| tx.send(PanelMsg));
    }

    /// Apply every answer waiting on the channel. Returns whether any panel
    /// actually changed, so the caller can mark the frame due.
    pub(super) fn drain(&self, app: &mut App) -> bool {
        let mut changed = false;
        while let Ok(data) = self.result_rx.try_recv() {
            if app.panels.len() != data.len()
                || app.panels.iter().zip(data.iter()).any(|(a, b)| a != b)
            {
                app.panels = data;
                changed = true;
            }
        }
        changed
    }
}

impl Drop for PanelThread {
    fn drop(&mut self) {
        // Same ordering as `RefreshThread`: drop the sender first so the
        // helper's `recv()` ends, then join.
        self.request_tx.take();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}