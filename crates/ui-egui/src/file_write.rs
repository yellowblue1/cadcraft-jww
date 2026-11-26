//! Writing the open drawing in the format its name asks for, the same in the desktop and browser
//! apps.

/// `d` as the file `name` names. A Jw_cad file holds only simple entities: the others are written
/// exploded.
pub fn write_file(d: &cadcraft_engine::doc::Drawing, name: &str, o: &cadcraft_io::SaveOptions) -> Result<Vec<u8>, String> {
    if cadcraft_io::Format::from_path(name) == Some(cadcraft_io::Format::Jww) {
        return cadcraft_io::jww::write(&cadcraft_engine::agent::exploded(d, cadcraft_io::jww::writes_whole)).map_err(|e| e.to_string());
    }
    cadcraft_io::write_with(d, name, o).map_err(|e| e.to_string())
}
