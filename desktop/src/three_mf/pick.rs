use super::{Element, HashSet, OBJECTS, Path, Result, Tags, ensure, open, small, xml};

// Bambu Studio stores each instance's identify_id as three little-endian RGB
// bytes. Object names and ordering cannot distinguish same-name components.
fn index(model: &Element, plate: usize) -> Option<Vec<(u32, &str)>> {
    let selected = model.tags("plate").nth(plate.checked_sub(1)?)?;
    if selected.meta("plater_id")?.parse::<usize>().ok()? != plate {
        return None;
    }
    let objects: HashSet<_> = model
        .tags("object")
        .filter_map(|o| o.attr("id").ok())
        .collect();
    let mut colors = HashSet::new();
    let mut instances = Vec::new();
    for instance in selected.tags("model_instance") {
        let object = instance.meta("object_id")?;
        let id = instance.meta("identify_id")?.parse::<u32>().ok()?;
        if !objects.contains(object) || !(1..=0xffffff).contains(&id) || !colors.insert(id) {
            return None;
        }
        instances.push((id, object));
    }
    (!instances.is_empty()).then_some(instances)
}

pub fn layer(path: &Path, plate: usize, kind: &str) -> Result<Vec<u8>> {
    ensure!(
        plate > 0 && matches!(kind, "index" | "top" | "pick"),
        "无效的打印盘或视图类型"
    );
    let mut archive = open(path)?;
    if kind == "index" {
        if ["top", "pick"].iter().any(|k| {
            archive
                .index_for_name(&format!("Metadata/{k}_{plate}.png"))
                .is_none()
        }) {
            return Ok(b"null".to_vec());
        }
        return Ok(serde_json::to_vec(&index(
            &xml(&mut archive, OBJECTS)?,
            plate,
        ))?);
    }
    let png = small(&mut archive, &format!("Metadata/{kind}_{plate}.png"))?;
    ensure!(
        png.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
            && png.len() >= 33
            && (1..=2048).contains(&u32::from_be_bytes(png[16..20].try_into()?))
            && (1..=2048).contains(&u32::from_be_bytes(png[20..24].try_into()?)),
        "打印盘点选图无效或尺寸过大"
    );
    Ok(png)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_name_instances_require_distinct_identifiers() -> Result<()> {
        let data = r#"<config>
            <object id="8"><metadata key="name" value="Washer"/></object>
            <object id="10"><metadata key="name" value="Washer"/></object>
            <plate><metadata key="plater_id" value="1"/>
                <model_instance><metadata key="object_id" value="8"/><metadata key="identify_id" value="208"/></model_instance>
                <model_instance><metadata key="object_id" value="10"/><metadata key="identify_id" value="219"/></model_instance>
                <model_instance><metadata key="object_id" value="10"/><metadata key="identify_id" value="263"/></model_instance>
            </plate></config>"#;
        let doc = Element::parse(data.as_bytes())?;
        assert_eq!(
            index(&doc, 1),
            Some(vec![(208, "8"), (219, "10"), (263, "10")])
        );
        assert!(index(&doc, 2).is_none());
        for id in ["0", "208", "unknown", "16777216"] {
            let changed = Element::parse(data.replace("219", id).as_bytes())?;
            assert!(index(&changed, 1).is_none());
        }
        Ok(())
    }
}
