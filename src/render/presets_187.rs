//! The OOXML preset shape table (ECMA-376 `presetShapeDefinitions.xml`).
use super::geom_paths::GeomResult;

/// The preset's paths and text rectangle in points, or None when the table has
/// no entry for `name` and the built-in drawing in [super::geom_paths] applies.
pub fn preset_shape_geom(
    _name: &str,
    _w: f32,
    _h: f32,
    _av_lst: &[(String, String)],
) -> Option<GeomResult> {
    None
}
