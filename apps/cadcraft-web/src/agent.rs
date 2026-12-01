//! `?open=message&origin=<parent origin>`: a page on another origin frames CADCraft, hands it the
//! drawing and lets its AI agent read and edit the open drawing, in the `ibisoffice-agent`
//! messages a host page's document pane speaks (ibisOffice's `docs/web-agent.md`):
//!
//! - CADCraft posts `{type: "need-file"}`; the parent answers `{type: "file", name, bytes}`
//!   (an `ArrayBuffer`), and CADCraft posts `{type: "ready"}` once the drawing is open.
//! - `{id, method, params?}` is answered `{id, ok, result}` or `{id, ok: false, error}`:
//!   `inspect` (the summary as JSON text; `params.area`, two corners, lists the entities touching
//!   that part of the drawing instead of the newest), `apply` (a list of operations, applied as one undo
//!   step: `cadcraft_engine::agent`), `state` (`{dirty, revision}` as JSON text) and `save` (the
//!   file's bytes, transferred; the drawing is then saved). `show` is answered and does nothing.
//!
//! Messages from any other origin or window are ignored, and CADCraft posts only to the parent at
//! the origin it was given, never `'*'`.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use cadcraft_ui_egui::CadApp;
use serde_json::{Value, json};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;

const SOURCE: &str = "ibisoffice-agent";

enum Incoming {
    File { name: String, bytes: Vec<u8> },
    Call { id: f64, method: String, params: Value },
}

pub struct AgentBridge {
    origin: String,
    inbox: Rc<RefCell<VecDeque<Incoming>>>,
    /// The drawing the parent sent is open and `ready` was posted.
    ready: bool,
}

/// The parent's origin from `?open=message&origin=...`, when CADCraft is framed by one.
fn parent_origin() -> Option<String> {
    let window = web_sys::window()?;
    let params = web_sys::UrlSearchParams::new_with_str(&window.location().search().ok()?).ok()?;
    if params.get("open").as_deref() != Some("message") {
        return None;
    }
    let origin = params.get("origin").filter(|o| !o.is_empty() && o != "*")?;
    window.parent().ok().flatten().filter(|p| !js_sys::Object::is(p, &window))?;
    Some(origin)
}

fn parent() -> Option<web_sys::Window> {
    web_sys::window()?.parent().ok().flatten()
}

fn object(entries: &[(&str, JsValue)]) -> JsValue {
    let o = js_sys::Object::new();
    for (k, v) in entries {
        let _ = js_sys::Reflect::set(&o, &JsValue::from_str(k), v);
    }
    o.into()
}

impl AgentBridge {
    /// The bridge, when a parent page framed CADCraft with `?open=message`.
    pub fn connect(ctx: &egui::Context) -> Option<Self> {
        let origin = parent_origin()?;
        let inbox: Rc<RefCell<VecDeque<Incoming>>> = Rc::default();
        let heard = inbox.clone();
        let expected = origin.clone();
        let ctx = ctx.clone();
        let listener = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |event: web_sys::MessageEvent| {
            if event.origin() != expected {
                return;
            }
            let from_parent = match (event.source(), parent()) {
                (Some(source), Some(parent)) => js_sys::Object::is(&source, &parent),
                _ => false,
            };
            if !from_parent {
                return;
            }
            let data = event.data();
            let get = |k: &str| js_sys::Reflect::get(&data, &JsValue::from_str(k)).unwrap_or(JsValue::UNDEFINED);
            if get("source").as_string().as_deref() != Some(SOURCE) {
                return;
            }
            let message = if get("type").as_string().as_deref() == Some("file") {
                let bytes = get("bytes");
                if !bytes.is_instance_of::<js_sys::ArrayBuffer>() {
                    return;
                }
                Incoming::File {
                    name: get("name").as_string().unwrap_or_else(|| "drawing.jww".into()),
                    bytes: js_sys::Uint8Array::new(&bytes).to_vec(),
                }
            } else if let (Some(id), Some(method)) = (get("id").as_f64(), get("method").as_string()) {
                let params = get("params");
                let params = if params.is_undefined() {
                    Value::Null
                } else {
                    js_sys::JSON::stringify(&params)
                        .ok()
                        .and_then(|s| s.as_string())
                        .and_then(|s| serde_json::from_str(&s).ok())
                        .unwrap_or(Value::Null)
                };
                Incoming::Call { id, method, params }
            } else {
                return;
            };
            heard.borrow_mut().push_back(message);
            ctx.request_repaint();
        });
        if let Some(window) = web_sys::window() {
            let _ = window.add_event_listener_with_callback("message", listener.as_ref().unchecked_ref());
        }
        listener.forget();
        let bridge = Self { origin, inbox, ready: false };
        bridge.post(&[("type", JsValue::from_str("need-file"))], None);
        Some(bridge)
    }

    fn post(&self, entries: &[(&str, JsValue)], transfer: Option<&js_sys::ArrayBuffer>) {
        let Some(parent) = parent() else { return };
        let mut all = vec![("source", JsValue::from_str(SOURCE))];
        all.extend(entries.iter().map(|(k, v)| (*k, v.clone())));
        let message = object(&all);
        let sent = match transfer {
            Some(buffer) => parent.post_message_with_transfer(&message, &self.origin, &js_sys::Array::of1(buffer)),
            None => parent.post_message(&message, &self.origin),
        };
        if let Err(e) = sent {
            log::warn!("couldn't answer the page that frames CADCraft: {e:?}");
        }
    }

    fn answer(&self, id: f64, result: Result<JsValue, String>, transfer: Option<&js_sys::ArrayBuffer>) {
        match result {
            Ok(result) => self.post(&[("id", JsValue::from_f64(id)), ("ok", JsValue::TRUE), ("result", result)], transfer),
            Err(error) => self.post(&[("id", JsValue::from_f64(id)), ("ok", JsValue::FALSE), ("error", JsValue::from_str(&error))], None),
        }
    }

    /// Each frame: open a drawing the parent sent, answer its calls on the open drawing, and say
    /// `ready` once the drawing is open.
    pub fn serve(&mut self, app: &mut CadApp) {
        loop {
            let Some(message) = self.inbox.borrow_mut().pop_front() else { break };
            match message {
                Incoming::File { name, bytes } => {
                    self.ready = false;
                    app.open_bytes(&name, &bytes);
                }
                Incoming::Call { id, method, params } => self.call(app, id, &method, &params),
            }
        }
        if !self.ready && app.session.state().is_ok() {
            self.ready = true;
            self.post(&[("type", JsValue::from_str("ready"))], None);
        }
    }

    fn call(&self, app: &mut CadApp, id: f64, method: &str, params: &Value) {
        let s = &mut app.session;
        let text = |v: Value| Ok(JsValue::from_str(&v.to_string()));
        match method {
            "inspect" => {
                let settings = s.doc().ok().and_then(cadcraft_io::jww::settings);
                let area = params.get("area").filter(|a| !a.is_null());
                self.answer(id, cadcraft_engine::agent::inspect(s, settings, area).and_then(text), None);
            }
            "state" => self.answer(id, text(cadcraft_engine::agent::state(s)), None),
            "apply" => {
                let ops = params.as_array().cloned().unwrap_or_default();
                let result = cadcraft_engine::agent::apply(s, &ops).map_err(|r| match r.index {
                    Some(i) => format!("operation {i}: {}", r.message),
                    None => r.message,
                });
                let result = result.and_then(|r| {
                    let settings = s.doc().ok().and_then(cadcraft_io::jww::settings);
                    let document = cadcraft_engine::agent::inspect(s, settings, None)?;
                    text(json!({"created": r["results"], "document": document}))
                });
                self.answer(id, result, None);
            }
            "save" => match self.save(app) {
                Ok(buffer) => self.answer(id, Ok(buffer.clone().into()), Some(&buffer)),
                Err(e) => self.answer(id, Err(e), None),
            },
            "show" => self.answer(id, Ok(JsValue::NULL), None),
            other => self.answer(id, Err(format!("unknown method `{other}`")), None),
        }
    }

    /// The open drawing in its own format, which then counts as saved.
    fn save(&self, app: &mut CadApp) -> Result<js_sys::ArrayBuffer, String> {
        let st = app.session.state_mut().map_err(|e| e.to_string())?;
        let name = st.title.clone();
        let bytes = crate::write_file(&st.doc, &name, &cadcraft_io::SaveOptions::default())?;
        st.saved = st.doc.clone();
        Ok(js_sys::Uint8Array::from(bytes.as_slice()).buffer())
    }
}
