use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ImageFormat, ImageReader, Limits, codecs::jpeg::JpegEncoder};
use serde_json::{Value, json};
use std::io::Cursor;

// Only use the raster fields. Decode with explicit limits and re-encode so the
// browser never receives printer-provided metadata, SVG or active content.
fn preview(encoded: &str) -> Result<String> {
    ensure!(encoded.len() <= 768 * 1024, "Kobra X 预览图过大");
    let bytes = STANDARD.decode(encoded).context("Kobra X 预览图编码无效")?;
    let format = image::guess_format(&bytes).context("Kobra X 预览图格式无效")?;
    ensure!(
        matches!(format, ImageFormat::Png | ImageFormat::Jpeg),
        "Kobra X 预览图格式不支持"
    );
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(1024);
    limits.max_image_height = Some(1024);
    limits.max_alloc = Some(32 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader.decode().context("Kobra X 预览图解码失败")?;
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 88).encode_image(&decoded.to_rgb8())?;
    Ok(format!("data:image/jpeg;base64,{}", STANDARD.encode(jpeg)))
}

fn material(p: &Value) -> Value {
    let color = p["paint_color"].as_array().and_then(|rgb| {
        let [r, g, b] = rgb.as_slice() else {
            return None;
        };
        let byte = |v: &Value| u8::try_from(v.as_u64()?).ok();
        Some(format!("#{:02X}{:02X}{:02X}", byte(r)?, byte(g)?, byte(b)?))
    });
    let kind = p["material_type"].as_str().filter(|v| {
        !v.is_empty()
            && v.len() <= 32
            && v.chars()
                .all(|c| c.is_alphanumeric() || " +_-().".contains(c))
    });
    json!({"index":p["paint_index"].as_u64(),"type":kind,"color":color,
        "used":p["filament_used"].as_f64().filter(|n|*n>=0.0)})
}

pub(super) fn summary(data: &Value) -> Result<Value> {
    let thumbnail = ["png_image", "thumbnail"]
        .into_iter()
        .find_map(|key| data[key].as_str().filter(|v| !v.is_empty()))
        .map(preview)
        .transpose()?;
    // KX returns an empty skip list for slices without Anycubic object metadata.
    let objects = data["objects_skip_parts"]
        .as_array()
        .filter(|items| !items.is_empty())
        .map(Vec::len);
    let mut materials = Vec::new();
    if let Some(paints) = data["paint_infos"].as_array() {
        ensure!(paints.len() <= 64, "Kobra X 耗材记录数量异常");
        materials.extend(paints.iter().map(material));
    }
    Ok(json!({"preview":thumbnail,"objects":objects,"materials":materials}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_material_fields_and_object_count() {
        let d = json!({
            "objects_skip_parts":["private string","private object"],
            "url":"http://private","svg_image":"<svg/>",
            "paint_infos":[{"paint_index":1,"material_type":"PLA","paint_color":[255,128,64],"filament_used":45.48,"private":"untrusted"}]
        });
        assert_eq!(
            summary(&d).unwrap(),
            json!({"objects":2,"preview":null,
            "materials":[{"index":1,"type":"PLA","color":"#FF8040","used":45.48}]})
        );
    }

    #[test]
    fn missing_kx_metadata_is_not_a_zero_object_plate() {
        let data = json!({"objects_skip_parts":[],"paint_infos":[],"thumbnail":""});
        assert_eq!(
            summary(&data).unwrap(),
            json!({"objects":null,"materials":[],"preview":null})
        );
    }

    #[test]
    fn rejects_malformed_or_active_content() {
        assert!(preview(&STANDARD.encode("<svg><script/></svg>")).is_err());
        assert!(preview(&STANDARD.encode(b"\x89PNG\r\n\x1a\n")).is_err());
        let invalid = json!({"material_type":"http://untrusted","paint_color":[-1,0,300],"filament_used":-20});
        assert_eq!(
            material(&invalid),
            json!({"index":null,"type":null,"color":null,"used":null})
        );
    }
}
