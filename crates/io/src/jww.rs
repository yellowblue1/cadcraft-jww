//! Jw_cad drawings (`.jww`), read and written through ezjww.
//!
//! A drawing is read through the DXF ezjww converts it to, as a DWG is. Each entity that came
//! from the file is marked with the index of the Jw_cad record it came from and a fingerprint of
//! itself as read ([`ORIGIN_APP`] xdata). Saving writes back, as they were in the file, the
//! records all of whose entities are still there unchanged, and writes the rest anew from what the
//! drawing holds: so what nobody touched keeps every Jw_cad attribute, and an edit costs only
//! what the entities it changed can say.
use crate::{IoError, Result, dxf_read};
use cadcraft_color::Color;
use cadcraft_doc::{Drawing, Entity, EntityKind, RawTag};
use cadcraft_geom::{Polyline, Segment};
use ezjww_core::{DxfDocument, DxfEntity, DxfTargetVersion, JwwDocument};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::f64::consts::TAU;

/// The xdata application that marks an entity read from a Jw_cad record.
pub const ORIGIN_APP: &str = "CADCRAFT_JWW";

/// Whether `bytes` are a Jw_cad drawing.
pub fn is_jww(bytes: &[u8]) -> bool {
    ezjww_core::detect_format(bytes) == Some(ezjww_core::CadFormat::Jww)
}

fn parse(bytes: &[u8]) -> Result<JwwDocument> {
    ezjww_core::parse_document_with_diagnostics(bytes).map(|p| p.document).map_err(|e| IoError::Format(format!("JWW: {e}")))
}

fn to_drawing(dxf: &DxfDocument) -> Result<Drawing> {
    let text = ezjww_core::document_to_string_with_version(dxf, DxfTargetVersion::Ac1024);
    dxf_read::read(text.as_bytes()).map_err(|e| IoError::Format(format!("{e} (in the DXF converted from this JWW)")))
}

/// How many DXF entities each of the document's records converts to.
fn entity_counts(doc: &JwwDocument) -> Vec<usize> {
    let mut one = JwwDocument { header: doc.header.clone(), entities: Vec::new(), block_defs: doc.block_defs.clone(), images: Vec::new() };
    doc.entities
        .iter()
        .map(|e| {
            one.entities = vec![e.clone()];
            ezjww_core::convert_document(&one).entities.len()
        })
        .collect()
}

/// A fingerprint of what an entity is: its geometry and the properties a Jw_cad record holds.
fn fingerprint(e: &Entity) -> String {
    let c = &e.common;
    let text = serde_json::to_string(&(&e.kind, &c.layer, &c.color, &c.linetype)).unwrap_or_default();
    // FNV-1a: stable across builds and platforms, unlike the std hasher.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{h:016x}")
}

fn origin_tags(record: usize, print: &str) -> Vec<RawTag> {
    vec![
        RawTag { code: 1001, value: ORIGIN_APP.into() },
        RawTag { code: 1071, value: record.to_string() },
        RawTag { code: 1000, value: print.into() },
    ]
}

/// An entity's origin mark: the record it was read from and its fingerprint as read.
struct Mark<'a> {
    at: usize,
    record: usize,
    print: &'a str,
}

fn mark(e: &Entity) -> Option<Mark<'_>> {
    let tags = &e.common.xdata;
    let at = tags.iter().position(|t| t.code == 1001 && t.value == ORIGIN_APP)?;
    let record = tags.get(at + 1).filter(|t| t.code == 1071)?.value.parse().ok()?;
    Some(Mark { at, record, print: &tags.get(at + 2).filter(|t| t.code == 1000)?.value })
}

/// The Jw_cad record `e` came from, while it is as it was read.
pub fn origin(e: &Entity) -> Option<usize> {
    let m = mark(e)?;
    let mut bare = e.clone();
    bare.common.xdata.drain(m.at..m.at + 3);
    (fingerprint(&bare) == m.print).then_some(m.record)
}

/// An empty Jw_cad drawing with the settings of a new one.
pub fn blank() -> Result<Vec<u8>> {
    let doc = ezjww_core::writer::input::from_value(ezjww_core::writer::input::new_document()).map_err(|e| IoError::Format(format!("JWW: {e}")))?;
    ezjww_core::to_jww_bytes(&doc).map_err(|e| IoError::Format(format!("JWW: {e}")))
}

/// The settings of a Jw_cad drawing an agent needs to read its coordinates: drawing units are
/// millimetres on the paper, so a length in the building is that times its layer group's scale.
pub fn settings(d: &Drawing) -> Option<Value> {
    let doc = parse(d.jww_source.as_deref()?).ok()?;
    let h = &doc.header;
    let paper = ["A0", "A1", "A2", "A3", "A4"].get(h.paper_size as usize).map_or_else(|| format!("code {}", h.paper_size), |p| (*p).to_string());
    let layers = ezjww_core::convert_document(&doc).layers;
    let used: std::collections::HashSet<&str> = d.model.iter().map(|e| e.common.layer.as_str()).collect();
    let groups: Vec<Value> = h
        .layer_groups
        .iter()
        .enumerate()
        .filter_map(|(g, group)| {
            let names: Vec<&str> = layers.iter().skip(g * 16).take(16).map(|l| l.name.as_str()).filter(|n| used.contains(n)).collect();
            (!names.is_empty() || g as u32 == h.write_layer_group)
                .then(|| json!({"group": g, "name": group.name, "scale": group.scale, "layers_in_use": names}))
        })
        .collect();
    Some(json!({"format": "jww", "units": "paper millimetres (a length in the building is the drawn length times its group's scale)",
        "paper": paper, "write_group": h.write_layer_group, "groups": groups}))
}

/// Read a Jw_cad drawing.
pub fn read(bytes: &[u8]) -> Result<Drawing> {
    let doc = parse(bytes)?;
    let dxf = ezjww_core::convert_document(&doc);
    let mut d = to_drawing(&dxf)?;
    let counts = entity_counts(&doc);
    let entities: Vec<Entity> = d.model.iter().map(|e| (**e).clone()).collect();
    // Marks follow records only while the converter gives each record's entities in order.
    if counts.iter().sum::<usize>() == entities.len() && entities.len() == dxf.entities.len() {
        let records = counts.iter().enumerate().flat_map(|(i, n)| std::iter::repeat_n(i, *n));
        let mut model = cadcraft_doc::EntityStore::new();
        for (mut e, record) in entities.into_iter().zip(records) {
            let print = fingerprint(&e);
            e.common.xdata.extend(origin_tags(record, &print));
            model.push(e);
        }
        d.model = model;
    }
    // Jw_cad has no layer colours: what is drawn by layer is written in BY_LAYER_PEN, so it is
    // shown in that pen's colour; and it is drawn on the layer Jw_cad itself would draw on.
    let t = tables(&doc);
    if let Some(aci) = t.pens.iter().find(|(_, pen)| *pen == BY_LAYER_PEN).and_then(|(aci, _)| u8::try_from(*aci).ok()) {
        for layer in &mut d.layers {
            layer.color = Color::Index(aci);
        }
    }
    if let Some(name) = t.layers.iter().find(|(_, at)| **at == t.write_layer).map(|(name, _)| name.clone()) {
        d.header.set_str("CLAYER", &name);
    }
    d.jww_source = Some(std::sync::Arc::from(bytes));
    Ok(d)
}

/// The pen an entity drawn by layer (or by block) is written in.
const BY_LAYER_PEN: u16 = 2;

/// The group and layer each DXF layer name stands for, and the ACI each pen colour is drawn in.
struct Tables {
    layers: HashMap<String, (u16, u16)>,
    pens: Vec<(i32, u16)>,
    write_layer: (u16, u16),
}

fn tables(doc: &JwwDocument) -> Tables {
    let dxf = ezjww_core::convert_document(doc);
    let layers = dxf.layers.iter().enumerate().map(|(i, l)| (l.name.clone(), ((i / 16) as u16, (i % 16) as u16))).collect();
    let mut probe = JwwDocument { header: doc.header.clone(), entities: Vec::new(), block_defs: Vec::new(), images: Vec::new() };
    probe.entities = (1..=9u16)
        .map(|pen| {
            ezjww_core::Entity::Line(ezjww_core::Line {
                base: ezjww_core::EntityBase { pen_style: 1, pen_color: pen, ..Default::default() },
                start_x: 0.0,
                start_y: 0.0,
                end_x: 1.0,
                end_y: 0.0,
            })
        })
        .collect();
    let pens = ezjww_core::convert_document(&probe)
        .entities
        .iter()
        .zip(1..=9u16)
        .filter_map(|(e, pen)| match e {
            DxfEntity::Line(l) => Some((l.color, pen)),
            _ => None,
        })
        .collect();
    let g = doc.header.write_layer_group;
    let l = doc.header.layer_groups.get(g as usize).map_or(0, |group| group.write_layer);
    Tables { layers, pens, write_layer: (u16::try_from(g).unwrap_or(0), u16::try_from(l).unwrap_or(0)) }
}

fn aci_rgb(aci: u8) -> (u8, u8, u8) {
    let c = cadcraft_color::aci_rgb(aci);
    (c.0, c.1, c.2)
}

impl Tables {
    fn pen(&self, color: &Color) -> u16 {
        let rgb = match color {
            Color::Index(i) => aci_rgb(*i),
            Color::True(c) => (c.0, c.1, c.2),
            Color::ByLayer | Color::ByBlock => return BY_LAYER_PEN,
        };
        let distance = |aci: i32| {
            let (r, g, b) = aci_rgb(u8::try_from(aci).unwrap_or(7));
            let d = |x: u8, y: u8| (i32::from(x) - i32::from(y)).pow(2);
            d(r, rgb.0) + d(g, rgb.1) + d(b, rgb.2)
        };
        self.pens.iter().min_by_key(|(aci, _)| distance(*aci)).map_or(BY_LAYER_PEN, |(_, pen)| *pen)
    }

    fn base(&self, e: &Entity) -> Value {
        let (group, layer) = self.layers.get(&e.common.layer).copied().unwrap_or(self.write_layer);
        json!({"group": 0, "pen_style": pen_style(&e.common.linetype), "pen_color": self.pen(&e.common.color),
            "pen_width": 0, "layer": layer, "layer_group": group, "flag": 0})
    }
}

fn pen_style(linetype: &str) -> u8 {
    const NAMES: [(&str, u8); 12] = [
        ("JWW_DASHED1", 2),
        ("JWW_DASHED2", 3),
        ("JWW_DASHED3", 4),
        ("JWW_DASHDOT1", 5),
        ("JWW_DASHDOT2", 6),
        ("JWW_DIVIDE1", 7),
        ("JWW_DIVIDE2", 8),
        ("JWW_CONSTRUCTION", 9),
        ("JWW_DASHDOT_X2", 16),
        ("JWW_DIVIDE_X2", 17),
        ("JWW_DASHED_X2", 18),
        ("JWW_DASHED_X4", 19),
    ];
    NAMES.iter().find(|(n, _)| n.eq_ignore_ascii_case(linetype)).map_or(1, |(_, s)| *s)
}

fn sweep(start: f64, end: f64) -> f64 {
    let s = (end - start).rem_euclid(TAU);
    if s == 0.0 { TAU } else { s }
}

fn arc(base: &Value, center: (f64, f64), radius: f64, start: f64, sweep: f64, tilt: f64, flatness: f64) -> Value {
    let full = (sweep - TAU).abs() < 1e-12;
    json!({"type": if full && flatness == 1.0 { "CIRCLE" } else { "ARC" }, "base": base, "center_x": center.0, "center_y": center.1,
        "radius": radius, "start_angle": if full { 0.0 } else { start.rem_euclid(TAU) }, "arc_angle": sweep,
        "tilt_angle": tilt, "flatness": flatness, "is_full_circle": full})
}

fn line(base: &Value, a: (f64, f64), b: (f64, f64)) -> Value {
    json!({"type": "LINE", "base": base, "start_x": a.0, "start_y": a.1, "end_x": b.0, "end_y": b.1})
}

/// The part of a record as read that a record of `kind` written anew stands for: the record
/// itself, or the member of a dimension.
fn source_part<'a>(source: &'a Value, kind: &Value) -> Option<&'a Value> {
    if source["type"] == *kind {
        return Some(source);
    }
    if source["type"] != "DIMENSION" {
        return None;
    }
    match kind.as_str()? {
        "TEXT" => Some(&source["text"]),
        "LINE" => Some(&source["line"]),
        "POINT" => source["aux_points"].get(0),
        _ => None,
    }
}

/// The Jw_cad records an entity is written as anew; `None` for one Jw_cad cannot hold (the
/// caller explodes those first). An entity changed from a record (or a dimension's member) of the
/// same type keeps what the drawing cannot say about it: its width and attribute flags, its colour
/// and line type while they are unchanged from `as_read`, and a text's anchor, font, spacing, dimension value settings, and its size and type while its size is
/// unchanged from `as_read`, the entity that record was read as.
fn records(t: &Tables, e: &Entity, source: Option<&Value>, as_read: Option<&Entity>) -> Option<Vec<Value>> {
    let mut out = new_records(t, e)?;
    for record in &mut out {
        writable_angles(record);
        if let Some(part) = source.and_then(|s| source_part(s, &record["type"])) {
            for key in ["pen_width", "flag"] {
                record["base"][key] = part["base"][key].clone();
            }
            // A drawing names only some of Jw_cad's colours and line types (none of SXF's): one left as read stays as written.
            let was = as_read.map(|r| &r.common);
            if was.is_some_and(|c| c.color == e.common.color) {
                record["base"]["pen_color"] = part["base"]["pen_color"].clone();
                if let Some(rgb) = part.get("color") {
                    record["color"] = rgb.clone();
                }
            }
            if record["type"] != "TEXT" && was.is_some_and(|c| c.linetype == e.common.linetype) {
                record["base"]["pen_style"] = part["base"]["pen_style"].clone();
            }
            if record["type"] == "TEXT" {
                record["base"]["pen_style"] = part["base"]["pen_style"].clone();
                for key in ["spacing", "font_name"] {
                    record[key] = part[key].clone();
                }
                let same = |a: f64, b: f64| (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0);
                // A text read back has a width factor fitted to its end point, not Jw_cad's character width.
                let unresized = match (&e.kind, as_read.map(|r| &r.kind)) {
                    (EntityKind::Text(now), Some(EntityKind::Text(was))) => same(now.height, was.height) && same(now.width_factor, was.width_factor),
                    _ => false,
                };
                let text_type = part["text_type"].as_u64().unwrap_or(0);
                if unresized {
                    for key in ["size_x", "size_y", "text_type"] {
                        record[key] = part[key].clone();
                    }
                } else {
                    // A preset (1..10) names its size: a text resized keeps only its style.
                    record["text_type"] = json!(text_type - text_type % 10000);
                }
            }
        }
        writable_base(record);
    }
    Some(out)
}

fn new_records(t: &Tables, e: &Entity) -> Option<Vec<Value>> {
    let mut base = t.base(e);
    if matches!(e.kind, EntityKind::Text(_)) {
        // A text's pen style is its anchor: its linetype would name some other anchor.
        base["pen_style"] = json!(1);
    }
    Some(match &e.kind {
        EntityKind::Line(l) => vec![line(&base, (l.a.x, l.a.y), (l.b.x, l.b.y))],
        EntityKind::Circle(c) => vec![arc(&base, (c.center.x, c.center.y), c.radius, 0.0, TAU, 0.0, 1.0)],
        EntityKind::Arc(a) => vec![arc(&base, (a.center.x, a.center.y), a.radius, a.start, sweep(a.start, a.end), 0.0, 1.0)],
        EntityKind::Ellipse(el) => {
            let r = el.major.x.hypot(el.major.y);
            vec![arc(&base, (el.center.x, el.center.y), r, el.start, sweep(el.start, el.end), el.major.y.atan2(el.major.x), el.ratio)]
        }
        EntityKind::Point(p) => vec![json!({"type": "POINT", "base": base, "x": p.p.x, "y": p.p.y,
            "is_temporary": false, "code": 0, "angle": 0.0, "scale": 0.0})],
        EntityKind::LwPolyline(p) => Polyline { vertices: p.vertices.clone(), closed: p.closed }
            .segments()
            .into_iter()
            .map(|s| match s {
                Segment::Line(l) => line(&base, (l.a.x, l.a.y), (l.b.x, l.b.y)),
                Segment::Arc { arc: a, .. } => arc(&base, (a.center.x, a.center.y), a.radius, a.start, sweep(a.start, a.end), 0.0, 1.0),
            })
            .collect(),
        EntityKind::Solid(s) => {
            // The corners are in DXF order (drawn 1, 2, 4, 3); ezjww's are drawn 1, 4, 2, 3.
            let c = &s.corners;
            vec![json!({"type": "SOLID", "base": base,
                "point1_x": c[0].x, "point1_y": c[0].y, "point4_x": c[1].x, "point4_y": c[1].y,
                "point2_x": c[3].x, "point2_y": c[3].y, "point3_x": c[2].x, "point3_y": c[2].y})]
        }
        EntityKind::Text(tx) => tx
            .value
            .lines()
            .filter(|l| !l.is_empty())
            .take(1)
            .map(|value| {
                let size_y = tx.height.max(0.1);
                let size_x = size_y * tx.width_factor.max(0.01);
                // Jw_cad measures a half-width character as half a size, and recomputes the end on save.
                let units: f64 = value.chars().map(|c| if c.is_ascii() { 0.5 } else { 1.0 }).sum();
                let length = units * size_x;
                let (sin, cos) = tx.rotation.sin_cos();
                json!({"type": "TEXT", "base": base, "start_x": tx.insert.x, "start_y": tx.insert.y,
                    "end_x": tx.insert.x + cos * length, "end_y": tx.insert.y + sin * length, "text_type": 0,
                    "size_x": size_x, "size_y": size_y, "spacing": 0.0, "angle": tx.rotation.to_degrees().rem_euclid(360.0),
                    "font_name": "ＭＳ ゴシック", "content": value})
            })
            .collect(),
        _ => return None,
    })
}

/// The attributes of a record that ezjww's writer cannot write yet (curve groups, solid flags, marker points,
/// dimension value settings that contradict themselves) are dropped, so the record keeps its
/// geometry and the rest.
fn writable_base(record: &mut Value) {
    let kind = record["type"].as_str().unwrap_or_default().to_string();
    writable_base_as(record, &kind);
    writable_angles(record);
}

/// Angles as the writer takes them: Jw_cad's own files hold clockwise sweeps, whole turns and
/// angles past a turn that mean the same figure.
fn writable_angles(record: &mut Value) {
    let num = |r: &Value, k: &str| r.get(k).and_then(Value::as_f64);
    if let (Some(mut start), Some(mut sweep)) = (num(record, "start_angle"), num(record, "arc_angle")) {
        if sweep < 0.0 {
            start += sweep;
            sweep = -sweep;
        }
        if sweep >= TAU - 1e-9 {
            record["type"] = json!("CIRCLE");
            record["is_full_circle"] = json!(true);
            record["arc_angle"] = json!(TAU);
            record["start_angle"] = json!(0.0);
        } else {
            record["start_angle"] = json!(start.rem_euclid(TAU) % TAU);
            record["arc_angle"] = json!(sweep);
        }
    }
    if record["type"] == "TEXT"
        && let Some(angle) = num(record, "angle")
    {
        record["angle"] = json!(angle.rem_euclid(360.0) % 360.0);
    }
    if record.get("text").is_some_and(Value::is_object)
        && let Some(angle) = num(&record["text"], "angle")
    {
        record["text"]["angle"] = json!(angle.rem_euclid(360.0) % 360.0);
    }
}

fn writable_base_as(record: &mut Value, kind: &str) {
    if let Some(base) = record.get_mut("base").and_then(Value::as_object_mut) {
        base.insert("group".into(), json!(0));
        if matches!(kind, "SOLID" | "CIRCLE_SOLID") {
            base.insert("flag".into(), json!(0));
        }
        let style = base.get("pen_style").and_then(Value::as_u64).unwrap_or(1);
        if kind == "POINT" || (kind == "TEXT" && !(1..=9).contains(&style)) {
            base.insert("pen_style".into(), json!(1));
        }
        if kind == "TEXT" {
            // A text's width is its dimension value settings, which only a dimension value holds.
            let flag = base.get("flag").and_then(Value::as_u64).unwrap_or(0);
            let width = base.get("pen_width").and_then(Value::as_u64).unwrap_or(0);
            if flag & 0x4010 == 0 || width & 0x300 == 0x300 || width & 0xc00 == 0xc00 {
                base.insert("pen_width".into(), json!(0));
            }
        }
    }
    for (member, as_kind) in [("line", "LINE"), ("text", "TEXT")] {
        if record.get(member).is_some_and(Value::is_object) {
            writable_base_as(&mut record[member], as_kind);
        }
    }
    for (list, as_kind) in [("aux_lines", "LINE"), ("aux_points", "POINT")] {
        if let Some(items) = record.get_mut(list).and_then(Value::as_array_mut) {
            items.iter_mut().for_each(|item| writable_base_as(item, as_kind));
        }
    }
}

/// Whether `e` is written to a Jw_cad file as it is, without exploding it first.
pub fn writes_whole(e: &Entity) -> bool {
    origin(e).is_some()
        || matches!(
            e.kind,
            EntityKind::Line(_)
                | EntityKind::Circle(_)
                | EntityKind::Arc(_)
                | EntityKind::Ellipse(_)
                | EntityKind::Point(_)
                | EntityKind::LwPolyline(_)
                | EntityKind::Solid(_)
                | EntityKind::Text(_)
        )
}

/// Write the model space as a Jw_cad drawing. Entities [`writes_whole`] refuses are left out:
/// explode them first.
pub fn write(d: &Drawing) -> Result<Vec<u8>> {
    let source = match d.jww_source.as_deref() {
        Some(bytes) => parse(bytes)?,
        None => parse(&blank()?)?,
    };
    let dto = serde_json::to_value(ezjww_core::schema::jww_document_to_dto(&source)).map_err(|e| IoError::Format(e.to_string()))?;
    let report = ezjww_core::writer::to_write_document(dto.clone(), true).map_err(|e| IoError::Format(format!("JWW: {e}")))?;
    let mut target = report.get("document").cloned().filter(|v| !v.is_null()).unwrap_or_else(ezjww_core::writer::input::new_document);
    let originals = dto.get("entities").and_then(Value::as_array).cloned().unwrap_or_default();
    let t = tables(&source);
    let counts = entity_counts(&source);
    // Marks travel with copies, also into other drawings: only a mark this drawing's own records
    // gave names one of them.
    let read_here: std::collections::HashMap<(usize, String), std::sync::Arc<Entity>> = match d.jww_source.as_deref() {
        Some(bytes) => read(bytes)?.model.iter().filter_map(|e| mark(e).map(|m| ((m.record, m.print.to_string()), e.clone()))).collect(),
        None => Default::default(),
    };
    let as_read = |e: &Entity| mark(e).and_then(|m| read_here.get(&(m.record, m.print.to_string())));
    let ours = |e: &Entity| as_read(e).and(mark(e)).map(|m| m.record);
    let origin_here = |e: &Entity| ours(e).and(origin(e));

    let model: Vec<&Entity> = d.model.iter().map(|e| e.as_ref()).collect();
    let mut present = vec![0usize; counts.len()];
    for e in &model {
        if let Some(r) = origin_here(e).filter(|r| *r < counts.len()) {
            present[r] += 1;
        }
    }
    // A record that shows nothing (a temporary point) has no entity anyone could change or delete.
    let kept: Vec<bool> = counts.iter().zip(&present).map(|(n, p)| n == p).collect();

    let mut entities: Vec<Value> = originals
        .iter()
        .zip(&kept)
        // The writer has no temporary points (Jw_cad's 仮点), which print nothing.
        .filter(|(v, k)| **k && v["is_temporary"] != true)
        .map(|(v, _)| {
            let mut v = v.clone();
            if let Some(o) = v.as_object_mut() {
                o.remove("block_name");
                o.remove("image");
            }
            writable_base(&mut v);
            v
        })
        .collect();
    let mut seen = vec![0usize; counts.len()];
    for e in model {
        if let Some(r) = origin_here(e).filter(|r| kept.get(*r).copied().unwrap_or(false)) {
            seen[r] += 1;
            if seen[r] <= counts[r] {
                continue;
            }
        }
        let source = ours(e).and_then(|r| originals.get(r));
        if let Some(r) = records(&t, e, source, as_read(e).map(|r| r.as_ref())) {
            entities.extend(r);
        }
    }
    target["entities"] = Value::Array(entities);
    let doc = ezjww_core::writer::input::from_value(target).map_err(|e| IoError::Format(format!("JWW: {e}")))?;
    ezjww_core::to_jww_bytes(&doc).map_err(|e| IoError::Format(format!("JWW: {e}")))
}
