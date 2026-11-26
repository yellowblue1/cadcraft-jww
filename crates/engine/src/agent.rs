//! What an AI agent reads of the open drawing and the operations it applies to it, the same in
//! the browser editor and on a file with no window (`cadcraft-cli agent`), as a host's
//! document tools call them.
//!
//! An operation list is applied whole or not at all, as one undo step, so Undo takes the agent's
//! edit back at once and what the person did before stays.
use crate::{Session, Value};
use cadcraft_doc::{Drawing, Entity};
use serde_json::json;

/// How many entities the summary lists with their geometry; the rest are counted.
const LISTED: u64 = 150;

/// An operation the drawing refused: `index` is the operation's (`None` when the list itself was
/// refused), and nothing was changed.
#[derive(Debug, Clone, PartialEq)]
pub struct Refused {
    pub index: Option<usize>,
    pub message: String,
}

/// The drawing as the agent reads it: layers, extents, counts and the entities (handles, layer,
/// geometry), with `settings` (the paper and scales of a Jw_cad drawing) when the caller has them.
pub fn inspect(s: &mut Session, settings: Option<Value>) -> Result<Value, String> {
    let mut summary = s.execute("drawing.inspect", &json!({"entities": false})).map_err(|e| e.to_string())?;
    // The newest are listed: what the person and the agent just drew is what the agent asks
    // about. Every text is listed besides, as the words of a drawing say what its parts are.
    let count = summary["entityCount"].as_u64().unwrap_or(0);
    let offset = count.saturating_sub(LISTED);
    let newest = s.execute("entities", &json!({"limit": LISTED, "offset": offset})).map_err(|e| e.to_string())?;
    let texts = s.execute("texts", &json!({"limit": 300})).map_err(|e| e.to_string())?;
    let used: std::collections::HashSet<String> = s.doc().map(|d| d.model.iter().map(|e| e.common.layer.clone()).collect()).unwrap_or_default();
    if let Some(o) = summary.as_object_mut() {
        // A Jw_cad drawing has 256 layers; the empty ones say nothing.
        let current = o.get("currentLayer").and_then(Value::as_str).map(str::to_string);
        if let Some(layers) = o.get_mut("layers").and_then(Value::as_array_mut) {
            layers.retain(|l| l["name"].as_str().is_some_and(|n| used.contains(n) || current.as_deref() == Some(n)));
        }
        for noise in ["blockEditor", "path", "title", "undo", "dimStyles", "textStyles", "layouts", "linetypes"] {
            o.remove(noise);
        }
        o.insert("entities".into(), newest["entities"].clone());
        o.insert("entitiesListed".into(), json!(format!("the newest {} of {count}, oldest first", count - offset)));
        o.insert("texts".into(), texts["texts"].clone());
        o.insert("kind".into(), json!("drawing"));
        o.insert("dirty".into(), json!(s.state().is_ok_and(crate::DocState::is_dirty)));
        if let Some(settings) = settings {
            o.insert("settings".into(), settings);
        }
    }
    Ok(summary)
}

/// `{ revision, dirty }`: the revision changes with every edit, undo and redo.
pub fn state(s: &Session) -> Value {
    let st = s.state().ok();
    json!({"revision": st.map_or(0, |st| st.revision), "dirty": st.is_some_and(crate::DocState::is_dirty)})
}

fn run(s: &mut Session, op: &Value) -> Result<Value, String> {
    let text = |k: &str| op.get(k).and_then(Value::as_str).map(str::to_string);
    let result = match op.get("op").and_then(Value::as_str) {
        Some("command") => {
            let id = text("command").ok_or("`command` (a command id) is required")?;
            let params = op.get("params").cloned().filter(|v| !v.is_null()).unwrap_or(json!({}));
            s.execute(&id, &params).map_err(|e| e.to_string())?
        }
        Some("command_line") => {
            let before = s.log.len();
            s.cmdline(&text("text").ok_or("`text` (a line typed at the command line) is required")?).map_err(|e| e.to_string())?;
            json!({"output": s.log.iter().skip(before).cloned().collect::<Vec<_>>()})
        }
        Some("script") => {
            let before = s.log.len();
            s.script(&text("text").ok_or("`text` (the lines of a script) is required")?).map_err(|e| e.to_string())?;
            json!({"output": s.log.iter().skip(before).cloned().collect::<Vec<_>>()})
        }
        Some(other) => return Err(format!("unknown op `{other}`: `command`, `command_line` or `script`")),
        None => return Err("`op` is required: `command`, `command_line` or `script`".into()),
    };
    // A command left waiting for input would take the person's next click.
    if let Some(running) = s.running.as_ref().map(|r| r.id.clone()) {
        s.cancel();
        return Err(format!("`{running}` was still asking for input ({}); give it every input it needs", s.prompt_text()));
    }
    Ok(result)
}

/// `d` with each model-space entity `whole` refuses exploded until its pieces are ones it takes
/// (a dimension into lines and text, a block reference into its block's entities): what a file
/// format that holds only simple entities is written from. A piece that explodes no further and
/// is still refused is left out.
pub fn exploded(d: &Drawing, whole: fn(&Entity) -> bool) -> Drawing {
    fn push(d: &Drawing, e: &Entity, whole: fn(&Entity) -> bool, depth: u8, out: &mut Vec<Entity>) {
        if whole(e) {
            out.push(e.clone());
        } else if depth < 16
            && let Some(parts) = crate::cmd::explode_kind(d, e)
        {
            for p in &parts {
                push(d, p, whole, depth + 1, out);
            }
        }
    }
    let mut flat = Vec::new();
    for e in d.model.iter() {
        push(d, e, whole, 0, &mut flat);
    }
    let mut out = d.clone();
    out.model = cadcraft_doc::EntityStore::new();
    for mut e in flat {
        if e.handle.0 == 0 || out.model.get(e.handle).is_some() {
            e.handle = out.new_handle();
        }
        out.model.push(e);
    }
    out
}

/// Apply `ops` in order as one undo step; a refused operation leaves the drawing as it was.
pub fn apply(s: &mut Session, ops: &[Value]) -> Result<Value, Refused> {
    let refused = |index, message| Refused { index, message };
    if s.running.is_some() {
        s.cancel();
    }
    let st = s.state_mut().map_err(|e| refused(None, e.to_string()))?;
    let (doc, undo, redo, selection) = (st.doc.clone(), st.undo.len(), st.redo.clone(), st.selection.clone());
    st.begin_undo_group();
    let mut results = Vec::with_capacity(ops.len());
    for (i, op) in ops.iter().enumerate() {
        match run(s, op) {
            Ok(r) => results.push(r),
            Err(message) => {
                if let Ok(st) = s.state_mut() {
                    st.end_undo_group();
                    st.doc = doc;
                    st.undo.truncate(undo);
                    st.redo = redo;
                    st.selection = selection;
                }
                s.touch();
                return Err(refused(Some(i), message));
            }
        }
    }
    if let Ok(st) = s.state_mut() {
        st.end_undo_group();
    }
    Ok(json!({"results": results}))
}
