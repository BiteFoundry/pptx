use crate::{
    audit::{plain, SlideAudit},
    ops::{bad, OpsError, Result},
    session::DeckSession,
};
use bitefoundry_pptx::{GraphicFrameKind, ShapeKind, ShapeNode};
use serde_json::{json, Value};
use std::path::Path;

fn shape(s: &ShapeNode) -> Value {
    let mut v = json!({"shape_id":s.id,"name":s.name,"xfrm":s.effective_xfrm,"alt_desc":s.alt_desc,"alt_title":s.alt_title});
    v["kind"] = match &s.kind {
        ShapeKind::Shape { text, .. } => {
            v["text"] = json!(text.as_deref().map(plain));
            json!("shape")
        }
        ShapeKind::Group { children, .. } => {
            v["children"] = json!(children.iter().map(shape).collect::<Vec<_>>());
            json!("group")
        }
        ShapeKind::Picture { .. } => json!("picture"),
        ShapeKind::Connector { .. } => json!("connector"),
        ShapeKind::GraphicFrame(GraphicFrameKind::Chart(c)) => {
            v["chart"] = json!(c);
            json!("chart")
        }
        ShapeKind::GraphicFrame(GraphicFrameKind::Table(t)) => {
            v["rows"] = json!(t
                .rows
                .iter()
                .map(|row| row.cells.iter().map(|c| plain(&c.text)).collect::<Vec<_>>())
                .collect::<Vec<_>>());
            json!("table")
        }
        _ => json!("graphic"),
    };
    v
}

pub fn run(path: &Path, name: &str, a: &Value, max: usize) -> Result<Value> {
    if !matches!(name, "info" | "outline" | "get" | "audit") {
        return Err(bad("pending Wave 3 implementation"));
    }
    let session = DeckSession::open(path)?;
    let deck = session.deck();
    match name {
        "info" => return Ok(json!(deck.summary())),
        "outline" => {
            return Ok(
                json!({"slides":deck.slides(),"layouts":deck.layouts().iter().map(|l|json!({"name":l.name,"part":l.part_path})).collect::<Vec<_>>()}),
            )
        }
        "audit" => return Ok(json!(SlideAudit::run(deck)?)),
        _ => {}
    }
    let filter = a["slide_id"].as_u64();
    let slides: Vec<_> = deck
        .slides()
        .iter()
        .filter(|s| filter.is_none_or(|id| id == s.slide_id as u64))
        .collect();
    if filter.is_some() && slides.is_empty() {
        return Err(OpsError::NotFound("slide not found".into()));
    }
    let offset = a["offset"].as_u64().unwrap_or(0) as usize;
    let mut page = json!({"slides":[],"next_offset":null});
    let mut used = 0;
    for (i, s) in slides.iter().enumerate().skip(offset) {
        let id = s.slide_id;
        let item = json!({"slide_id":id,"index":s.index,"title":s.title,"hidden":s.hidden,
           "notes":deck.notes(id)?.map(|n|plain(&n.body)),
            "shapes":deck.shapes(id)?.iter().map(shape).collect::<Vec<_>>()
        });
        let encoded = item.to_string();
        let next = (i + 1 < slides.len()).then_some(i + 1);
        let size = encoded.chars().count() + usize::from(i != offset);
        let envelope = json!({"slides":[],"next_offset":next}).to_string().len();
        if used + size + envelope > max || (i == offset && a.get("char_offset").is_some()) {
            if i != offset {
                break;
            }
            // Preserve even a single oversized slide by returning resumable JSON fragments.
            let start = a["char_offset"].as_u64().unwrap_or(0) as usize;
            let chars: Vec<_> = encoded.chars().skip(start).collect();
            let fragment = |n: usize| {
                let more = n < chars.len();
                json!({"slide_id":id,"fragment":chars[..n].iter().collect::<String>(),"next_offset":if more{Some(i)}else{next},"next_char_offset":more.then_some(start+n)})
            };
            let (mut lo, mut hi) = (0, chars.len().min(max));
            while lo < hi {
                let n = (lo + hi).div_ceil(2);
                if fragment(n).to_string().chars().count() <= max {
                    lo = n
                } else {
                    hi = n - 1
                }
            }
            if lo == 0 {
                return Err(bad(
                    "invalid char_offset or insufficient --max-output-chars",
                ));
            }
            return Ok(fragment(lo));
        }
        used += size;
        page["slides"].as_array_mut().unwrap().push(item);
        page["next_offset"] = json!(next);
    }
    Ok(page)
}
