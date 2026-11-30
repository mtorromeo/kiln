//! What is on screen, for automated tests. Only in a build with the
//! `debug-state` feature: after every render, [`App::dump_state`] writes
//! [`PATH`] as one line of JSON. `seq` grows with each render, so a test
//! knows when the screen has changed.

use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};

use super::{App, Item};

/// Where the state is written. `/tmp` is a RAM disk on the device.
pub const PATH: &str = "/tmp/kiln-state.json";

static SEQ: AtomicU64 = AtomicU64::new(0);

impl App {
    /// Writes the state of the screen that [`App::render`] has just pushed.
    /// `shown` is the visible slice of the list starting at `scroll`.
    pub(super) fn dump_state(&self, shown: &[Item], scroll: usize, selected: usize, len: usize) {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed) + 1;
        let frame = self.stack.last();
        let selectable = self.selectable_row(selected);
        let (tabs, tab) = self.page_tabs();
        let tab = tabs.get(tab);
        let state = json!({
            "seq": seq,
            "page": frame.map(|f| format!("{:?}", f.page)),
            "tab": tab,
            "path": self.stack.iter().skip(1).map(|l| self.title(l)).collect::<Vec<_>>().join(" › "),
            "sel": selectable.then_some(selected),
            "sel_title": (selectable && len > 0).then(|| self.row_title(selected)),
            "count": len,
            "scroll": scroll,
            "rows": shown
                .iter()
                .map(|it| {
                    let sync = self.sync_glyph(&it.action);
                    json!([it.title, it.value, format!("{:?}", it.kind), it.badge, it.on, sync])
                })
                .collect::<Vec<Value>>(),
            "dialog": self.dialog.as_ref().map(|d| json!({
                "title": d.title,
                "text": d.text,
                "options": d.options.iter().map(|(o, _)| o.as_ref()).collect::<Vec<_>>(),
                "selected": d.selected,
            })),
            "osk": self.osk.as_ref().map(|(o, _)| json!({"prompt": o.prompt, "text": o.text})),
            "toast": self.toast.as_ref().map(|(t, _)| t),
            "info": self.info_open() && self.on_game_row(),
            "info_sync": self.ui.get_info_sync().to_string(),
            "syncing": self.sync_running(),
            "busy": self.updates.busy(),
        });
        // Written beside the target and renamed, so a reader never sees a
        // half-written line. Errors are ignored: this only serves tests.
        let tmp = format!("{PATH}.tmp");
        if std::fs::write(&tmp, format!("{state}\n")).is_ok() {
            let _ = std::fs::rename(&tmp, PATH);
        }
    }
}
