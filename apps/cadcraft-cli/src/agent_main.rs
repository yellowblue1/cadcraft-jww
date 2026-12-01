//! `cadcraft-agent`: an agent's reads and edits of a drawing file with no window, the same ones
//! the browser editor answers (`cadcraft_engine::agent`), for a server that has no window.
//!
//! ```text
//! cadcraft-agent new <out>                              a blank drawing (its kind from the extension)
//! cadcraft-agent inspect <file> [--name <shown name>] [--area <[[x,y],[x,y]]>]
//!                                                       the summary, as JSON on stdout; with an
//!                                                       area, its entities are those touching it
//! cadcraft-agent apply <file> <operations.json> -o <out>
//! cadcraft-agent render <file> --width <px> --out-dir <dir>   <dir>/<stem>-1.png
//! ```
//!
//! A refusal exits 1 with `{"error": {"index", "message"}}` (an operation's) or
//! `{"error": "..."}` (the file's) on stdout; nothing is written then.
use cadcraft_engine::Session;
use serde_json::{Value, json};
use std::path::Path;

fn refuse(error: Value) -> ! {
    println!("{}", json!({ "error": error }));
    std::process::exit(1);
}

fn open(path: &str) -> Session {
    let mut s = Session::new();
    if let Err(e) = s.execute("open", &json!({ "path": path })) {
        refuse(json!(e.to_string()));
    }
    s
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

fn write(s: &Session, out: &str) {
    let d = s.doc().unwrap_or_else(|e| refuse(json!(e.to_string())));
    match cadcraft_cli::write_file(d, out, &cadcraft_io::SaveOptions::default()) {
        Ok(bytes) => {
            if let Err(e) = std::fs::write(out, bytes) {
                eprintln!("{out}: {e}");
                std::process::exit(2);
            }
        }
        Err(e) => refuse(json!(e)),
    }
}

fn main() {
    // A copy of this program started to read or write a DWG file does only that.
    if let Some(code) = cadcraft_io::dwg_worker::serve_if_asked() {
        std::process::exit(code);
    }
    cadcraft_io::dwg_worker::use_own_worker();
    cadcraft_cli::install_io();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("new") => {
            let Some(out) = args.get(1) else { usage() };
            let mut s = Session::new();
            s.new_drawing(true);
            if cadcraft_io::Format::from_path(out) == Some(cadcraft_io::Format::Jww) {
                match cadcraft_io::jww::blank() {
                    Ok(bytes) => std::fs::write(out, bytes).unwrap_or_else(|e| {
                        eprintln!("{out}: {e}");
                        std::process::exit(2)
                    }),
                    Err(e) => refuse(json!(e.to_string())),
                }
            } else {
                write(&s, out);
            }
        }
        Some("inspect") => {
            let Some(file) = args.get(1) else { usage() };
            let mut s = open(file);
            let settings = s.doc().ok().and_then(cadcraft_io::jww::settings);
            let area =
                flag(&args, "--area").map(|a| serde_json::from_str::<Value>(a).unwrap_or_else(|e| refuse(json!(format!("--area is not JSON: {e}")))));
            match cadcraft_engine::agent::inspect(&mut s, settings, area.as_ref()) {
                Ok(mut summary) => {
                    if let (Some(name), Some(o)) = (flag(&args, "--name"), summary.as_object_mut()) {
                        o.insert("name".into(), json!(name));
                    }
                    println!("{summary}");
                }
                Err(e) => refuse(json!(e)),
            }
        }
        Some("apply") => {
            let (Some(file), Some(ops), Some(out)) = (args.get(1), args.get(2), flag(&args, "-o")) else { usage() };
            let text = std::fs::read_to_string(ops).unwrap_or_else(|e| refuse(json!(format!("{ops}: {e}"))));
            let ops: Vec<Value> = serde_json::from_str(&text).unwrap_or_else(|e| refuse(json!(format!("the operations are not a JSON list: {e}"))));
            let mut s = open(file);
            match cadcraft_engine::agent::apply(&mut s, &ops) {
                Ok(result) => {
                    write(&s, out);
                    println!("{}", json!({ "replaced": 0, "results": result["results"] }));
                }
                Err(r) => refuse(json!({ "index": r.index, "message": r.message })),
            }
        }
        Some("render") => {
            let (Some(file), Some(dir)) = (args.get(1), flag(&args, "--out-dir")) else { usage() };
            let width: u32 = flag(&args, "--width").and_then(|w| w.parse().ok()).unwrap_or(960);
            let s = open(file);
            let d = s.doc().unwrap_or_else(|e| refuse(json!(e.to_string())));
            let png = cadcraft_io::png(d, &cadcraft_engine::doc::Space::Model, width, width * 2 / 3).unwrap_or_else(|e| refuse(json!(e.to_string())));
            let stem = Path::new(file).file_stem().and_then(|s| s.to_str()).unwrap_or("drawing");
            let out = Path::new(dir).join(format!("{stem}-1.png"));
            std::fs::write(&out, png).unwrap_or_else(|e| {
                eprintln!("{}: {e}", out.display());
                std::process::exit(2)
            });
        }
        _ => usage(),
    }
}

fn usage() -> ! {
    eprintln!(
        "usage: cadcraft-agent new <out> | inspect <file> [--name n] [--area json] | apply <file> <ops.json> -o <out> | render <file> --width px --out-dir dir"
    );
    std::process::exit(2);
}
