//! `ui.render`, the method that needs a terminal screen; everything else (including `ui.key` and
//! `ui.text`) is the automation interface's, answered the same way by every host.

use hallway_automation::{Host, dispatch};
use serde_json::{Value, json};

use crate::render_text;

/// Answer any automation method, including `ui.render`; `size` is the screen's.
///
/// # Errors
/// As [`dispatch`].
pub fn answer(host: &mut Host, method: &str, params: &Value, size: (u16, u16)) -> Result<Value, String> {
    match method {
        "ui.render" => {
            let dim =
                |k: &str, d: u16, min: u16| params.get(k).and_then(Value::as_u64).and_then(|v| u16::try_from(v).ok()).unwrap_or(d).clamp(min, 500);
            let (w, h) = (dim("width", size.0, 20), dim("height", size.1, 8));
            Ok(json!({"width": w, "height": h, "text": render_text(&host.session.view_arc(), w, h), "revision": host.session.revision()}))
        }
        _ => dispatch(host, method, params),
    }
}
