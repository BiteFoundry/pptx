//! Effects, patterns, picture recoloring and media pipelines of the raster sink.
use bitefoundry_pixel_ui::PixelSurface;
use bitefoundry_pptx::{xml_util::REL_IMAGE, *};
use cosmic_text::{
    Attrs, Buffer, CacheKeyFlags, Family, FontSystem, LayoutGlyph, Metrics, Shaping, SwashCache,
};
use pptx_cli::render::*;
use std::{collections::HashSet, io::Cursor, sync::Arc};
use tiny_skia::{Color as SkColor, Paint, PathBuilder, Pixmap, Rect, Transform};

const SLIDE: &str = "ppt/slides/slide1.xml";

fn deck(content: &str, media: &[(&str, Vec<u8>)]) -> PptxDeck {
    let d = PptxDeck::blank().unwrap();
    let mut w = WorkingParts::new(d.package());
    let mut xml = w
        .read_utf8(SLIDE)
        .unwrap()
        .replace("</p:spTree>", &format!("{content}</p:spTree>"));
    for (i, (name, bytes)) in media.iter().enumerate() {
        let id = w
            .ensure_rel(SLIDE, REL_IMAGE, &format!("../media/{name}"), false)
            .unwrap();
        w.stage(&format!("ppt/media/{name}"), bytes.clone());
        xml = xml.replace(&format!("\"media{i}\""), &format!("\"{id}\""));
    }
    w.stage(SLIDE, xml);
    let patch = w.into_patch_and_replay(false).unwrap().0;
    PptxDeck::from_bytes(
        d.package().save_patched_to_bytes(&patch).unwrap(),
        Default::default(),
    )
    .unwrap()
}

/// The 960 x 540 pt slide at 2 pixels per point.
fn render(d: &PptxDeck) -> Vec<u8> {
    render_slide_rgba(
        d,
        256,
        1920,
        1080,
        &mut FontSystem::new(),
        &mut SwashCache::new(),
        &mut MediaCache::new(),
    )
    .unwrap()
}

/// The pixel at (x, y) points of a [render].
fn at(data: &[u8], x: f32, y: f32) -> [u8; 4] {
    let (x, y) = ((x * 2.) as usize, (y * 2.) as usize);
    data[4 * (y * 1920 + x)..][..4].try_into().unwrap()
}

fn shape(id: u32, props: &str) -> String {
    format!(
        r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="item"/><p:cNvSpPr/><p:nvPr/></p:nvSpPr>
    <p:spPr><a:xfrm><a:off x="{}" y="127000"/><a:ext cx="1016000" cy="762000"/></a:xfrm>
    <a:prstGeom prst="rect"/>{props}</p:spPr></p:sp>"#,
        (id - 2) * 1270000
    )
}

/// A 60 pt square picture at \`x\` points.
fn picture(id: u32, x: i64, media: usize, blip: &str, mode: &str) -> String {
    format!(
        r#"<p:pic><p:nvPicPr><p:cNvPr id="{id}" name="picture"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr>
        <p:blipFill><a:blip r:embed="media{media}">{blip}</a:blip>{mode}</p:blipFill>
        <p:spPr><a:xfrm><a:off x="{}" y="127000"/><a:ext cx="762000" cy="762000"/></a:xfrm>
        <a:prstGeom prst="rect"/></p:spPr></p:pic>"#,
        x * 12700
    )
}

fn png(w: u32, h: u32, color: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let mut pix = Pixmap::new(w, h).unwrap();
    for (i, px) in pix.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
        px.copy_from_slice(&color(i as u32 % w, i as u32 / w));
    }
    pix.encode_png().unwrap()
}

fn rect_path(w: f32, h: f32) -> Vec<PathCmd> {
    geom_paths::preset_geom_path("rect", &[], w, h).outline()
}

fn solid_layer(w: u32, h: u32, color: [u8; 4]) -> Pixmap {
    let mut pix = Pixmap::new(w, h).unwrap();
    pix.fill(SkColor::from_rgba8(color[0], color[1], color[2], color[3]));
    pix
}

fn alpha(pix: &Pixmap, x: f32, y: f32, scale: f32, origin: [f32; 4]) -> u8 {
    let px = ((x - origin[0]) * scale) as u32;
    let py = ((y - origin[1]) * scale) as u32;
    pix.pixel(px, py).unwrap().alpha()
}

fn close(a: u8, b: u8, tolerance: u8) -> bool {
    a.abs_diff(b) <= tolerance
}

#[test]
fn shadow_and_glow_render_through_the_scene() {
    let shadow = r#"<a:solidFill><a:srgbClr val="00FF00"/></a:solidFill><a:effectLst><a:outerShdw blurRad="76200" dist="76200" dir="2700000"><a:srgbClr val="000000"><a:alpha val="50000"/></a:srgbClr></a:outerShdw></a:effectLst>"#;
    let glow = r#"<a:solidFill><a:srgbClr val="00FF00"/></a:solidFill><a:effectLst><a:glow rad="101600"><a:srgbClr val="FF0000"/></a:glow></a:effectLst>"#;
    let px = render(&deck(&(shape(2, shadow) + &shape(3, glow)), &[]));
    // The shape spans 0 to 80 pt; its shadow is moved 4.2 pt right and fades over 3 pt each side.
    assert_eq!(at(&px, 40., 40.), [0, 255, 0, 255]);
    let [inside, edge, beyond] = [82., 84.2, 88.].map(|x| at(&px, x, 40.)[0]);
    assert!(close(inside, 128, 12), "{inside}");
    assert!(inside < edge && edge < beyond, "{inside} {edge} {beyond}");
    assert!(beyond >= 250, "{beyond}");
    // The glow shape starts at 100 pt; an 8 pt glow is strongest at the edge.
    let [near, mid, far] = [99., 96., 91.].map(|x| at(&px, x, 40.));
    assert!(near[0] == 255 && near[1] < 40, "{near:?}");
    assert!(
        near[1] < mid[1] && mid[1] < far[1],
        "{near:?} {mid:?} {far:?}"
    );
    assert!(far[1] >= 250, "{far:?}");
}

#[test]
fn effect_layers_are_cached_per_scale() {
    let path = rect_path(40., 30.);
    let effect = SceneEffect::Glow {
        color: [255, 0, 0, 255],
        radius_pt: 6.,
    };
    let mut media = MediaCache::new();
    let first = media.effect(&path, &effect, 2.).unwrap();
    assert!(Arc::ptr_eq(
        &first,
        &media.effect(&path, &effect, 2.).unwrap()
    ));
    assert!(!Arc::ptr_eq(
        &first,
        &media.effect(&path, &effect, 3.).unwrap()
    ));
    let (pix, r) = &*first;
    assert!(r[0] < -5. && r[2] > 50., "{r:?}");
    assert_eq!(alpha(pix, 20., 15., 2., *r), 255);
    assert!(alpha(pix, -2., 15., 2., *r) > 0);
}

#[test]
fn inner_shadow_stays_inside_the_shape() {
    let path = rect_path(40., 40.);
    let (shadow, r) = inner_shadow_pixmap(&path, [0, 0, 0, 255], 8., [4., 4.], 2.).unwrap();
    // The outside, moved 4 pt right and down, darkens the top and left edges.
    assert!(alpha(&shadow, 1., 20., 2., r) > 200);
    assert!(alpha(&shadow, 20., 1., 2., r) > 200);
    assert!(alpha(&shadow, 6., 20., 2., r) > 0);
    assert_eq!(alpha(&shadow, 20., 20., 2., r), 0);
    assert_eq!(alpha(&shadow, 38.5, 38.5, 2., r), 0);
    assert_eq!(alpha(&shadow, -1., 20., 2., r), 0);
    let mut fill = solid_layer(80, 80, [0, 255, 0, 255]);
    fill.draw_pixmap(
        (r[0] * 2.) as i32,
        (r[1] * 2.) as i32,
        shadow.as_ref(),
        &Default::default(),
        Transform::identity(),
        None,
    );
    let (edge, center) = (fill.pixel(2, 40).unwrap(), fill.pixel(40, 40).unwrap());
    assert!(
        edge.green() < 60 && center.green() == 255,
        "{edge:?} {center:?}"
    );
}

#[test]
fn soft_edge_fades_the_border_only() {
    let path = rect_path(40., 40.);
    let mut layer = solid_layer(80, 80, [0, 128, 255, 255]);
    soft_edge(&mut layer, [0., 0., 40., 40.], &path, 10., 2.);
    let a = |x, y| alpha(&layer, x, y, 2., [0.; 4]);
    assert_eq!(a(20., 20.), 255);
    assert_eq!(a(11., 20.), 255);
    assert!(a(0.25, 20.) < 30, "{}", a(0.25, 20.));
    assert!((60..200).contains(&a(5., 20.)), "{}", a(5., 20.));
    assert!(a(0.25, 20.) < a(2.5, 20.) && a(2.5, 20.) < a(7.5, 20.));
    let p = layer.pixel(10, 40).unwrap();
    assert!(
        p.blue() == p.alpha() && p.green() <= p.alpha() / 2 + 1,
        "{p:?}"
    );
}

#[test]
fn reflection_mirrors_below_with_a_fade() {
    let mut layer = solid_layer(80, 80, [255, 0, 0, 255]);
    let blue = Rect::from_xywh(0., 40., 80., 40.).unwrap();
    let mut paint = Paint::default();
    paint.set_color_rgba8(0, 0, 255, 255);
    layer.fill_rect(blue, &paint, Transform::identity(), None);
    let spec = Reflection {
        blur_pt: 0.,
        offset: [0., 2.],
        start_alpha: 0.5,
        end_alpha: 0.,
        end_pos: 1.,
    };
    let (out, r) = reflection_pixmap(&layer, [10., 20., 40., 40.], &spec, 2.).unwrap();
    assert_eq!(r, [10., 62., 40., 40.]);
    // The shape's blue bottom comes first, at half opacity, then the red top fades out.
    let top = out.pixel(40, 0).unwrap();
    assert!(
        top.blue() > 0 && top.red() == 0 && close(top.alpha(), 127, 2),
        "{top:?}"
    );
    let low = out.pixel(40, 60).unwrap();
    assert!(
        low.red() > 0 && low.blue() == 0 && close(low.alpha(), 31, 3),
        "{low:?}"
    );
    assert!(out.pixel(40, 79).unwrap().alpha() <= 2);
    let blurred = reflection_pixmap(
        &layer,
        [0., 0., 40., 40.],
        &Reflection {
            blur_pt: 6.,
            ..spec
        },
        2.,
    )
    .unwrap()
    .0;
    let seam = blurred.pixel(40, 40).unwrap();
    assert!(seam.red() > 0 && seam.blue() > 0, "{seam:?}");
}

const PRESETS: [&str; 54] = [
    "pct5",
    "pct10",
    "pct20",
    "pct25",
    "pct30",
    "pct40",
    "pct50",
    "pct60",
    "pct70",
    "pct75",
    "pct80",
    "pct90",
    "horz",
    "vert",
    "ltHorz",
    "ltVert",
    "dkHorz",
    "dkVert",
    "narHorz",
    "narVert",
    "dashHorz",
    "dashVert",
    "cross",
    "dnDiag",
    "upDiag",
    "ltDnDiag",
    "ltUpDiag",
    "dkDnDiag",
    "dkUpDiag",
    "wdDnDiag",
    "wdUpDiag",
    "dashDnDiag",
    "dashUpDiag",
    "diagCross",
    "smCheck",
    "lgCheck",
    "smGrid",
    "lgGrid",
    "dotGrid",
    "smConfetti",
    "lgConfetti",
    "horzBrick",
    "diagBrick",
    "solidDmnd",
    "openDmnd",
    "dotDmnd",
    "plaid",
    "sphere",
    "weave",
    "divot",
    "shingle",
    "wave",
    "trellis",
    "zigZag",
];

#[test]
fn every_preset_pattern_tiles_fg_and_bg() {
    let (fg, bg) = ([200, 30, 30, 255], [240, 240, 255, 255]);
    let blank = PptxDeck::blank().unwrap();
    let mut fonts = FontSystem::new();
    let mut distinct = HashSet::new();
    for preset in PRESETS {
        let bits = pattern_bits(preset);
        let set: u32 = bits.iter().map(|b| b.count_ones()).sum();
        assert!(set > 0 && set < 64, "{preset}");
        if preset != "lgGrid" {
            assert!(distinct.insert(bits), "{preset} repeats another preset");
        }
        let scene = SlideScene {
            width_pt: 48.,
            height_pt: 48.,
            ops: vec![SceneOp::PatternFill {
                path: rect_path(48., 48.),
                preset: preset.into(),
                fg,
                bg,
            }],
            ..Default::default()
        };
        // 64 pixels over 48 pt: one pixel per pattern cell, 64 tiles.
        let mut data = vec![0; 64 * 64 * 4];
        render_scene_to_surface(
            &scene,
            &blank,
            1,
            &mut MediaCache::new(),
            &mut fonts,
            &mut SwashCache::new(),
            &mut PixelSurface::new(&mut data, 64, 64),
            [0., 0., 64., 64.],
        );
        let count = |c: [u8; 4]| data.as_chunks::<4>().0.iter().filter(|p| **p == c).count();
        assert_eq!(count(fg), set as usize * 64, "{preset}");
        assert_eq!(count(bg), (64 - set as usize) * 64, "{preset}");
        let row = |y: usize| bits[y % 8] & 0x80 != 0;
        assert_eq!(&data[..4] == fg.as_slice(), row(0), "{preset}");
    }
    assert_eq!(distinct.len(), 53);
    assert_eq!(pattern_bits("lgGrid"), pattern_bits("cross"));
    assert_eq!(pattern_bits("unknown"), pattern_bits("pct50"));
    assert_eq!(
        pattern_bits("dnDiag")[0],
        0x80,
        "downward lines start top left"
    );
    let tile = pattern_tile("smCheck", fg, bg).unwrap();
    let colors: HashSet<_> = tile
        .pixels()
        .iter()
        .map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    assert_eq!(colors.len(), 2);
}

#[test]
fn picture_effects_recolor_and_tile() {
    let solid = png(16, 16, |_, _| [200, 100, 50, 255]);
    let halves = png(16, 16, |x, _| {
        if x < 8 {
            [255, 0, 0, 255]
        } else {
            [0, 0, 255, 255]
        }
    });
    let stretch = "<a:stretch><a:fillRect/></a:stretch>";
    let xml = [
        picture(2, 0, 0, "", stretch),
        picture(3, 72, 0, "<a:grayscl/>", stretch),
        picture(
            4,
            144,
            0,
            r#"<a:duotone><a:srgbClr val="000080"/><a:srgbClr val="FFFF00"/></a:duotone>"#,
            stretch,
        ),
        picture(5, 216, 0, r#"<a:lum bright="30000"/>"#, stretch),
        picture(6, 288, 0, r#"<a:alphaModFix amt="50000"/>"#, stretch),
        picture(
            7,
            360,
            1,
            "",
            r#"<a:tile tx="0" ty="0" sx="100000" sy="100000" flip="none" algn="tl"/>"#,
        ),
        picture(8, 432, 1, "", stretch),
    ]
    .concat();
    let d = deck(&xml, &[("solid.png", solid), ("halves.png", halves)]);
    let px = render(&d);
    let center = |x: f32| at(&px, x + 30., 40.);
    assert_eq!(center(0.), [200, 100, 50, 255]);
    let [r, g, b, _] = center(72.);
    assert!(
        r == g && g == b && close(r, 118, 2),
        "grayscale {r} {g} {b}"
    );
    let duo = center(144.);
    assert!(
        close(duo[0], 118, 3) && close(duo[1], 118, 3) && close(duo[2], 69, 3),
        "duotone {duo:?}"
    );
    let lum = center(216.);
    assert!(
        lum[0] == 255 && close(lum[1], 177, 3) && close(lum[2], 127, 3),
        "lum {lum:?}"
    );
    let faded = center(288.);
    assert!(
        close(faded[0], 228, 3) && close(faded[1], 178, 3) && close(faded[2], 153, 3),
        "alpha {faded:?}"
    );
    // 16 pixels tile at 12 pt: red and blue alternate every 6 pt instead of stretching.
    let tiles: Vec<_> = [3., 9., 15., 21., 51.]
        .map(|x| at(&px, 360. + x, 40.))
        .into();
    assert_eq!(
        tiles.iter().map(|p| p[0] > p[2]).collect::<Vec<_>>(),
        [true, false, true, false, true]
    );
    assert!(
        at(&px, 432. + 21., 40.)[0] > 200,
        "stretched halves keep red to 30 pt"
    );
}

#[test]
fn tiff_decodes_within_limits() {
    let tiff = |w, h| {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([10, 200, 30, 255]));
        let mut out = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut out, image::ImageFormat::Tiff)
            .unwrap();
        out.into_inner()
    };
    let stretch = "<a:stretch><a:fillRect/></a:stretch>";
    let d = deck(
        &(picture(2, 0, 0, "", stretch) + &picture(3, 72, 1, "", stretch)),
        &[("photo.tiff", tiff(4, 4)), ("wide.tif", tiff(8193, 1))],
    );
    let mut media = MediaCache::new();
    let pix = media
        .get(&d, 1, "ppt/media/photo.tiff")
        .pixmap
        .clone()
        .unwrap();
    assert_eq!([pix.width(), pix.height()], [4, 4]);
    assert!(media.get(&d, 1, "ppt/media/wide.tif").pixmap.is_none());
    assert_eq!(at(&render(&d), 30., 40.), [10, 200, 30, 255]);
}

const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="10" height="10" fill="#ff0000"/><rect x="10" width="10" height="10" fill="#0000ff"/></svg>"##;

#[test]
fn svg_rasters_are_cached_and_bounded() {
    let fonts = FontSystem::new();
    let mut media = MediaCache::new();
    let first = media.svg(&fonts, SVG, [40, 20]).unwrap();
    assert!(Arc::ptr_eq(
        &first,
        &media.svg(&fonts, SVG, [40, 20]).unwrap()
    ));
    let large = media.svg(&fonts, SVG, [80, 40]).unwrap();
    assert_eq!([large.width(), large.height()], [80, 40]);
    assert_eq!(first.pixel(5, 10).unwrap().red(), 255);
    assert_eq!(first.pixel(35, 10).unwrap().blue(), 255);
    let png = svg_to_png_bytes(SVG, 64, 32).unwrap();
    let img = image::load_from_memory(&png).unwrap().into_rgba8();
    assert_eq!(img.dimensions(), (64, 32));
    assert_eq!(img.get_pixel(8, 16).0, [255, 0, 0, 255]);
    assert_eq!(img.get_pixel(56, 16).0, [0, 0, 255, 255]);
    assert!(svg_to_png_bytes(SVG, 9000, 10).is_err());
    assert!(svg_to_png_bytes(SVG, 5000, 5000).is_err());
    assert!(svg_to_png_bytes(b"not svg", 10, 10).is_err());
}

/// A 100 x 100 pixel EMF with one rectangle of \`rgb\` and no outline.
fn emf(rgb: [u8; 3]) -> Vec<u8> {
    let color = u32::from(rgb[0]) | u32::from(rgb[1]) << 8 | u32::from(rgb[2]) << 16;
    let records: [(u32, Vec<u32>); 5] = [
        (39, vec![1, 0, color, 0]),
        (37, vec![1]),
        (37, vec![0x8000_0008]),
        (43, vec![0, 0, 100, 100]),
        (14, vec![0, 16, 20]),
    ];
    let body: usize = records.iter().map(|(_, r)| 8 + 4 * r.len()).sum();
    let header = [
        0,
        0,
        99,
        99,
        0,
        0,
        2646,
        2646,
        0x464D_4520,
        0x10000,
        (88 + body) as u32,
        6,
        2,
        0,
        0,
        0,
        1000,
        1000,
        264,
        264,
    ];
    let mut out = Vec::new();
    for (kind, fields) in std::iter::once((1, header.to_vec())).chain(records) {
        out.extend(kind.to_le_bytes());
        out.extend(((8 + 4 * fields.len()) as u32).to_le_bytes());
        for v in fields {
            out.extend(v.to_le_bytes());
        }
    }
    out
}

#[test]
fn emf_converts_once_and_draws_as_svg() {
    let stretch = "<a:stretch><a:fillRect/></a:stretch>";
    let d = deck(
        &picture(2, 0, 0, "", stretch),
        &[("chart.emf", emf([20, 160, 90]))],
    );
    let part = "ppt/media/chart.emf";
    let svg = vector_media(&d, part).expect("EMF converts to SVG");
    assert!(
        Arc::ptr_eq(&svg, &vector_media(&d, part).unwrap()),
        "second call reuses the conversion"
    );
    let fonts = FontSystem::new();
    let mut media = MediaCache::new();
    let pix = media.svg(&fonts, &svg, [50, 50]).unwrap();
    assert!(Arc::ptr_eq(
        &pix,
        &media.svg(&fonts, &svg, [50, 50]).unwrap()
    ));
    let p = pix.pixel(25, 25).unwrap();
    assert_eq!(
        [p.red(), p.green(), p.blue(), p.alpha()],
        [20, 160, 90, 255]
    );
    let scene = SlideScene::build(&d, 256, &mut FontSystem::new()).unwrap();
    assert!(scene
        .ops
        .iter()
        .any(|op| matches!(op, SceneOp::DrawSvg { .. })));
    assert_eq!(at(&render(&d), 30., 40.), [20, 160, 90, 255]);
}

fn draw(ops: Vec<SceneOp>, size: [u32; 2], fonts: &mut FontSystem) -> Vec<u8> {
    let scene = SlideScene {
        width_pt: size[0] as f32 / 2.,
        height_pt: size[1] as f32 / 2.,
        ops,
        ..Default::default()
    };
    let mut data = vec![0; (size[0] * size[1] * 4) as usize];
    render_scene_to_surface(
        &scene,
        &PptxDeck::blank().unwrap(),
        1,
        &mut MediaCache::new(),
        fonts,
        &mut SwashCache::new(),
        &mut PixelSurface::new(&mut data, size[0], size[1]),
        [0., 0., size[0] as f32, size[1] as f32],
    );
    data
}

fn fill(x: f32, y: f32, w: f32, h: f32, fill: SceneFill) -> SceneOp {
    let mut p = PathBuilder::new();
    p.push_rect(Rect::from_xywh(x, y, w, h).unwrap());
    let path = p.finish().unwrap();
    let mut cmds = vec![];
    for seg in path.segments() {
        if let tiny_skia::PathSegment::MoveTo(pt) = seg {
            cmds.push(PathCmd::MoveTo(pt.x, pt.y));
        } else if let tiny_skia::PathSegment::LineTo(pt) = seg {
            cmds.push(PathCmd::LineTo(pt.x, pt.y));
        }
    }
    cmds.push(PathCmd::Close);
    SceneOp::FillPath {
        path: cmds,
        fill,
        even_odd: false,
    }
}

#[test]
fn one_stop_gradients_and_empty_clips_match_pdf() {
    let mut fonts = FontSystem::new();
    let px = |data: &[u8], x: usize, y: usize| -> [u8; 4] {
        data[4 * (y * 200 + x)..][..4].try_into().unwrap()
    };
    let red = [255, 0, 0, 255];
    let data = draw(
        vec![
            fill(
                0.,
                0.,
                50.,
                100.,
                SceneFill::LinearGradient {
                    start: [0., 0.],
                    end: [0., 0.],
                    stops: vec![(0.3, red)],
                },
            ),
            fill(
                50.,
                0.,
                50.,
                100.,
                SceneFill::RadialGradient {
                    center: [75., 50.],
                    radius: 0.,
                    stops: vec![(0., [0, 0, 255, 255])],
                },
            ),
        ],
        [200, 200],
        &mut fonts,
    );
    assert_eq!(px(&data, 50, 100), red);
    assert_eq!(px(&data, 150, 100), [0, 0, 255, 255]);
    let green = SceneFill::Solid([0, 255, 0, 255]);
    let data = draw(
        vec![
            SceneOp::PushClip([10., 10., 0., 0.]),
            fill(0., 0., 100., 30., green.clone()),
            SceneOp::PopClip,
            SceneOp::PushClipPath(vec![]),
            fill(0., 30., 100., 30., green.clone()),
            SceneOp::PopClip,
            SceneOp::PushClip([0., 60., 10., 10.]),
            fill(0., 60., 100., 40., green),
            SceneOp::PopClip,
        ],
        [200, 200],
        &mut fonts,
    );
    assert_eq!(px(&data, 100, 20), [0, 255, 0, 255], "empty rectangle clip");
    assert_eq!(px(&data, 100, 90), [0, 255, 0, 255], "empty path clip");
    assert_eq!(
        px(&data, 10, 130),
        [0, 255, 0, 255],
        "valid clip draws inside"
    );
    assert_eq!(px(&data, 100, 130), [0; 4], "valid clip still clips");
}

fn run(fonts: &mut FontSystem, bold: bool, italic: bool) -> ShapedTextRun {
    let mut buffer = Buffer::new_empty(Metrics::new(24., 30.));
    buffer.set_text(
        "IIII",
        &Attrs::new().family(Family::SansSerif),
        Shaping::Advanced,
        None,
    );
    buffer.shape_until_scroll(fonts, false);
    let mut glyphs: Vec<LayoutGlyph> = buffer.layout_runs().next().unwrap().glyphs.to_vec();
    if italic {
        for g in &mut glyphs {
            g.cache_key_flags |= CacheKeyFlags::FAKE_ITALIC;
        }
    }
    ShapedTextRun {
        baseline: [10., 40.],
        font_id: glyphs[0].font_id,
        glyphs,
        size_pt: 24.,
        color: [0, 0, 0, 255],
        bold,
        italic,
        underline: false,
        strike: false,
        source_byte_span: 0..4,
        text: "IIII".into(),
    }
}

fn text_ops(r: ShapedTextRun, transform: SceneOp) -> Vec<SceneOp> {
    vec![
        transform,
        SceneOp::DrawText {
            shape_id: 1,
            box_pt: [0., 0., 200., 100.],
            runs: vec![r],
            measure: Default::default(),
        },
        SceneOp::PopTransform,
    ]
}

/// Ink pixels, and the mean x of the ink in the top and bottom thirds of the rows that have ink.
fn ink(data: &[u8], w: usize) -> (usize, f32, f32) {
    let points: Vec<(usize, usize)> = data
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, p)| p[3] > 128)
        .map(|(i, _)| (i % w, i / w))
        .collect();
    let (top, bottom) = points
        .iter()
        .fold((usize::MAX, 0), |(t, b), p| (t.min(p.1), b.max(p.1)));
    let third = (bottom - top) / 3;
    let mean = |keep: &dyn Fn(usize) -> bool| {
        let xs: Vec<f32> = points
            .iter()
            .filter(|p| keep(p.1))
            .map(|p| p.0 as f32)
            .collect();
        xs.iter().sum::<f32>() / xs.len() as f32
    };
    (
        points.len(),
        mean(&|y| y < top + third),
        mean(&|y| y > bottom - third),
    )
}

#[test]
fn faux_bold_and_italic_survive_rotation_and_clips() {
    let mut fonts = FontSystem::new();
    let (c, s) = (30f32.to_radians().cos(), 30f32.to_radians().sin());
    let rotate = || SceneOp::PushTransform([c, s, -s, c, 60., 0.]);
    let mut paint = |bold, italic, op: SceneOp| {
        let r = run(&mut fonts, bold, italic);
        draw(text_ops(r, op), [400, 200], &mut fonts)
    };
    let regular = paint(false, false, rotate());
    let bold = paint(true, false, rotate());
    let italic = paint(false, true, rotate());
    let (plain, ..) = ink(&regular, 400);
    assert!(plain > 200, "{plain}");
    assert!(
        ink(&bold, 400).0 as f32 > plain as f32 * 1.1,
        "{} {plain}",
        ink(&bold, 400).0
    );
    let changed = regular
        .as_chunks::<4>()
        .0
        .iter()
        .zip(italic.as_chunks::<4>().0)
        .filter(|(a, b)| a[3].abs_diff(b[3]) > 128)
        .count();
    assert!(ink(&italic, 400).0 > 200 && changed > 100, "{changed}");
    // An identity transform under a clip takes the same compositing path; the shear leans right.
    let upright = || SceneOp::PushTransform([1., 0., 0., 1., 0., 0.]);
    let clipped = |ops: Vec<SceneOp>| {
        [
            vec![SceneOp::PushClip([0., 0., 200., 100.])],
            ops,
            vec![SceneOp::PopClip],
        ]
        .concat()
    };
    let r = run(&mut fonts, false, false);
    let (_, top, bottom) = ink(
        &draw(clipped(text_ops(r, upright())), [400, 200], &mut fonts),
        400,
    );
    let r = run(&mut fonts, false, true);
    let (_, i_top, i_bottom) = ink(
        &draw(clipped(text_ops(r, upright())), [400, 200], &mut fonts),
        400,
    );
    assert!(
        i_top - i_bottom > top - bottom + 4.,
        "{i_top} {i_bottom} {top} {bottom}"
    );
    let r = run(&mut fonts, true, false);
    let wide = ink(
        &draw(clipped(text_ops(r, upright())), [400, 200], &mut fonts),
        400,
    )
    .0;
    let r = run(&mut fonts, false, false);
    let thin = ink(
        &draw(clipped(text_ops(r, upright())), [400, 200], &mut fonts),
        400,
    )
    .0;
    assert!(wide as f32 > thin as f32 * 1.1, "{wide} {thin}");
}

#[test]
fn scene_wires_inner_shadow_soft_edge_reflection_and_compound_arrow_lines() {
    let inner = shape(
        2,
        r#"<a:solidFill><a:srgbClr val="EEEEEE"/></a:solidFill>
        <a:effectLst><a:innerShdw blurRad="50800" dist="76200" dir="2700000"><a:srgbClr val="000000"/></a:innerShdw></a:effectLst>"#,
    );
    let soft = shape(
        3,
        r#"<a:solidFill><a:srgbClr val="FF0000"/></a:solidFill>
        <a:effectLst><a:softEdge rad="152400"/></a:effectLst>"#,
    );
    let refl = shape(
        4,
        r#"<a:solidFill><a:srgbClr val="0000FF"/></a:solidFill>
        <a:effectLst><a:reflection dist="0" dir="5400000" stA="60000" endA="0" endPos="50000"/></a:effectLst>"#,
    );
    let line = r#"<p:cxnSp><p:nvCxnSpPr><p:cNvPr id="5" name="conn"/><p:cNvCxnSpPr/><p:nvPr/></p:nvCxnSpPr>
        <p:spPr><a:xfrm><a:off x="3810000" y="508000"/><a:ext cx="1270000" cy="0"/></a:xfrm>
        <a:prstGeom prst="line"/><a:ln w="76200" cmpd="dbl"><a:solidFill><a:srgbClr val="112233"/></a:solidFill>
        <a:tailEnd type="triangle" w="med" len="med"/></a:ln></p:spPr></p:cxnSp>"#;
    let d = deck(&format!("{inner}{soft}{refl}{line}"), &[]);
    let scene = SlideScene::build(&d, 256, &mut FontSystem::new()).unwrap();
    let has_inner = scene.ops.iter().any(|op| {
        matches!(
            op,
            SceneOp::EffectLayer {
                effect: SceneEffect::InnerShadow { .. },
                ..
            }
        )
    });
    assert!(has_inner, "expected InnerShadow EffectLayer");
    let groups = scene
        .ops
        .iter()
        .filter(|op| matches!(op, SceneOp::FilteredGroup { .. }))
        .count();
    assert_eq!(groups, 2, "expected softEdge and reflection FilteredGroups");

    let range = &scene.shape_op_ranges[&5];
    let bands: Vec<&[PathCmd]> = scene.ops[range.clone()]
        .iter()
        .filter_map(|op| match op {
            SceneOp::StrokePath { path, .. } => Some(path.as_slice()),
            _ => None,
        })
        .collect();
    assert_eq!(bands.len(), 2, "cmpd=dbl should emit 2 stroke bands");
    for band in bands {
        let max_x = band
            .iter()
            .filter_map(|c| match *c {
                PathCmd::MoveTo(x, _) | PathCmd::LineTo(x, _) => Some(x),
                _ => None,
            })
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(
            max_x < 99.0,
            "arrow shaft band should stop short of tip, got {max_x}"
        );
    }

    let img = render(&d);
    let inner_corner = at(&img, 3., 13.);
    let inner_center = at(&img, 45., 45.);
    assert!(
        inner_corner[0] + 30 < inner_center[0],
        "inner shadow should darken top-left: corner={inner_corner:?} center={inner_center:?}"
    );
    let soft_edge_px = at(&img, 100.5, 40.);
    let soft_center_px = at(&img, 140., 40.);
    assert!(
        soft_edge_px[1] > soft_center_px[1] + 80,
        "soft edge should fade toward white: edge={soft_edge_px:?} center={soft_center_px:?}"
    );
    let refl_px = at(&img, 240., 75.);
    let far_px = at(&img, 240., 140.);
    assert!(
        refl_px[2] > 200 && refl_px[0] + 40 < far_px[0],
        "reflection should tint below shape: refl={refl_px:?} far={far_px:?}"
    );

    let dir = tempfile::tempdir().unwrap();
    let pdf = dir.path().join("effects.pdf");
    pptx_cli::export::export_pdf(
        &d,
        &pdf,
        &pptx_cli::export::ExportOptions {
            overwrite: true,
            ..Default::default()
        },
    )
    .unwrap();
    let pdf_bytes = std::fs::read(&pdf).unwrap();
    assert!(pdf_bytes.starts_with(b"%PDF") && pdf_bytes.len() > 500);
}
