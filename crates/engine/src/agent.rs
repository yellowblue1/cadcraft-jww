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
/// The entities are those touching `area` (two corners `[[x,y],[x,y]]`) when it is given, so the
/// agent can name the objects of the part it is about to change; otherwise the newest.
pub fn inspect(s: &mut Session, settings: Option<Value>, area: Option<&Value>) -> Result<Value, String> {
    let mut summary = s.execute("drawing.inspect", &json!({"entities": false})).map_err(|e| e.to_string())?;
    // Without an area the newest are listed: what the person and the agent just drew is what the
    // agent asks about. Every text is listed besides, as the words of a drawing say what its parts are.
    let count = summary["entityCount"].as_u64().unwrap_or(0);
    let (listed, described) = match area {
        Some(window) => {
            let found = s.execute("entities", &json!({"window": window, "crossing": true, "limit": LISTED})).map_err(|e| e.to_string())?;
            let matched = found["count"].as_u64().unwrap_or(0);
            let returned = found["returned"].as_u64().unwrap_or(0);
            let described = if matched == 0 {
                "none touch the area; check its corners against the drawing's extents and `settings.units`".to_string()
            } else if returned < matched {
                format!("{returned} of the {matched} touching the area; give a smaller area to see the rest")
            } else {
                format!("all {matched} touching the area")
            };
            (found, described)
        }
        None => {
            let offset = count.saturating_sub(LISTED);
            let newest = s.execute("entities", &json!({"limit": LISTED, "offset": offset})).map_err(|e| e.to_string())?;
            (newest, format!("the newest {} of {count}, oldest first", count - offset))
        }
    };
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
        o.insert("entities".into(), listed["entities"].clone());
        o.insert("entitiesListed".into(), json!(described));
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
    let typed = matches!(op.get("op").and_then(Value::as_str), Some("command_line" | "script"));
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
        let asking = s.prompt_text();
        s.cancel();
        let enter = if typed { " (an empty input is Enter, which ends a selection)" } else { "" };
        return Err(format!("`{running}` was still asking for input at `{asking}`; give it every input it needs{enter}"));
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

#[cfg(test)]
mod tests {
    use super::*;

    fn handles(summary: &Value) -> Vec<String> {
        summary["entities"].as_array().unwrap().iter().map(|e| e["handle"].as_str().unwrap().to_string()).collect()
    }

    #[test]
    fn an_area_lists_the_entities_touching_it_however_old() {
        let mut s = Session::new();
        let wall = s.execute("line", &json!({"points": [[4.5, -15.0], [4.5, -6.0]]})).unwrap();
        let wall = wall["handles"][0].as_str().unwrap().to_string();
        for i in 0..200 {
            let x = 100.0 + f64::from(i);
            s.execute("line", &json!({"points": [[x, 0.0], [x, 1.0]]})).unwrap();
        }
        let newest = inspect(&mut s, None, None).unwrap();
        assert_eq!(handles(&newest).len(), 150);
        let area = json!([[4.0, -10.0], [5.0, -9.0]]);
        let around = inspect(&mut s, None, Some(&area)).unwrap();
        assert_eq!(around["entitiesListed"], json!("all 1 touching the area"));
        assert_eq!(handles(&around), vec![wall.clone()]);
        assert!(!handles(&newest).contains(&wall));

        let crowded = inspect(&mut s, None, Some(&json!([[0.0, 0.0], [400.0, 1.0]]))).unwrap();
        assert_eq!(handles(&crowded).len(), 150);
        assert_eq!(crowded["entitiesListed"], json!("150 of the 200 touching the area; give a smaller area to see the rest"));
        let empty = inspect(&mut s, None, Some(&json!([[-50.0, -50.0], [-40.0, -40.0]]))).unwrap();
        assert!(empty["entitiesListed"].as_str().unwrap().starts_with("none touch the area"));
    }

    #[test]
    fn a_command_left_waiting_says_what_it_was_asking() {
        let mut s = Session::new();
        s.execute("line", &json!({"points": [[0.0, 0.0], [1.0, 0.0]]})).unwrap();
        let refused = apply(&mut s, &[json!({"op": "script", "text": "ERASE\nW\n-1,-1\n2,1\n"})]).unwrap_err();
        assert_eq!(refused.index, Some(0));
        assert!(refused.message.contains("at `ERASE Select objects"), "{}", refused.message);
        assert!(refused.message.contains("an empty input is Enter"), "{}", refused.message);
        assert_eq!(s.doc().unwrap().model.len(), 1);

        let refused = apply(&mut s, &[json!({"op": "command_line", "text": "MOVE"})]).unwrap_err();
        assert!(refused.message.contains("at `MOVE"), "{}", refused.message);
    }
}
