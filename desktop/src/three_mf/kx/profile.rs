//! Pinned OrcaSlicer profiles. See resources/kx/README.md for source and defaults.
use super::*;

const PROFILES: &str = include_str!("../../../resources/kx/profiles.json");

pub(super) fn config(
    src: &Value,
    materials: &[(String, String)],
    changes: &Value,
) -> Result<Value> {
    let n = materials.len();
    ensure!((1..=4).contains(&n), "Kobra X 单盘支持 1 至 4 种耗材。");
    let nozzles = src["nozzle_diameter"]
        .as_array()
        .context("工程未指定喷嘴。")?;
    ensure!(
        !nozzles.is_empty() && nozzles.iter().all(|v| numeric(v).ok() == Some(0.4)),
        "Kobra X 仅支持转换 0.4 mm 喷嘴工程。"
    );
    let mut profiles: Value = serde_json::from_str(PROFILES)?;
    let mut cfg = profiles["base"].take();
    ensure!(
        cfg["nozzle_type"] == "hardened_steel" && cfg["single_extruder_multi_material"] == "1",
        "Kobra X 喷嘴或换料配置异常。"
    );
    // Snapmaker Orca validates 10–18 mm even when KX cut retraction is disabled.
    // Only omit the vendor's unused zero in this exact disabled configuration.
    if cfg["enable_long_retraction_when_cut"] == "0"
        && cfg["long_retractions_when_cut"] == json!(["0"])
        && cfg["retraction_distances_when_cut"] == json!(["0"])
    {
        cfg.as_object_mut()
            .context("Kobra X 机型配置无效。")?
            .remove("retraction_distances_when_cut");
    }
    let presets = materials
        .iter()
        .map(|(kind, color)| {
            let p = &profiles["materials"][kind.as_str()];
            ensure!(
                p["filament_type"] == kind.as_str(),
                "Kobra X 尚未核实 {kind} 耗材配置，请使用 PLA、PETG 或单色 TPU 95A。"
            );
            ensure!(
                kind != "TPU" || n == 1,
                "Kobra X 的 TPU 95A 仅支持单色外置供料。"
            );
            ensure!(
                color.len() == 7
                    && color.starts_with('#')
                    && color[1..].bytes().all(|b| b.is_ascii_hexdigit()),
                "Kobra X 耗材颜色无效。"
            );
            Ok(p)
        })
        .collect::<Result<Vec<_>>>()?;
    for key in presets[0]
        .as_object()
        .context("Kobra X 耗材配置缺失。")?
        .keys()
    {
        let fields = presets
            .iter()
            .map(|p| p[key].as_str().context("Kobra X 耗材参数不完整。"))
            .collect::<Result<Vec<_>>>()?;
        cfg[key] = json!(fields);
    }
    cfg["filament_colour"] = json!(materials.iter().map(|(_, color)| color).collect::<Vec<_>>());
    cfg["curr_bed_type"] = json!("Textured PEI Plate");
    cfg["version"] = json!("2.4.1");
    cfg["label_objects"] = json!("1");
    cfg["different_settings_to_system"] = json!(vec![""; n + 2]);
    cfg["inherits_group"] = json!(vec![""; n + 2]);
    cfg["enable_prime_tower"] = json!(if n > 1 { "1" } else { "0" });
    // Orca's default purge vector and row-major matrix for a shared nozzle.
    cfg["flush_volumes_vector"] = json!(vec!["140"; 2 * n]);
    cfg["flush_volumes_matrix"] = json!(
        (0..n * n)
            .map(|i| if i / n == i % n { "0" } else { "280" })
            .collect::<Vec<_>>()
    );

    // Only carry process settings across machine families. Imported scripts,
    // filament temperatures and bed profiles are never used.
    let mut values = json!({});
    for key in PROCESS {
        if !src[key].is_null() && src[key] != "nil" {
            values[key] = json!(numeric(&src[key])?);
        }
    }
    for key in ["enable_support", "support_on_build_plate_only"] {
        if !src[key].is_null() {
            ensure!(
                matches!(src[key].as_str(), Some("0" | "1")),
                "工程支撑参数无效。"
            );
            cfg[key] = src[key].clone();
        }
    }
    if let Some(kind) = src["support_type"].as_str() {
        ensure!(
            matches!(
                kind,
                "normal(auto)" | "tree(auto)" | "normal(manual)" | "tree(manual)"
            ),
            "Kobra X 不支持此支撑类型。"
        );
        cfg["support_type"] = json!(kind);
    }
    if !src["support_threshold_angle"].is_null() {
        let angle = numeric(&src["support_threshold_angle"])?;
        ensure!((0.0..=90.0).contains(&angle), "支撑阈值角度无效。");
        cfg["support_threshold_angle"] = json!(angle.to_string());
    }
    for (k, v) in changes.as_object().context("工艺预设无效。")? {
        values[k] = v.clone();
    }
    edit::apply_settings(&mut cfg, &values)?;
    let height = numeric(&cfg["layer_height"])?;
    ensure!(
        (numeric(&cfg["min_layer_height"][0])?..=numeric(&cfg["max_layer_height"][0])?)
            .contains(&height),
        "Kobra X 0.4 mm 喷嘴支持 0.08 至 0.28 mm 层高。"
    );
    for i in 0..n {
        let low = numeric(&cfg["nozzle_temperature_range_low"][i])?;
        let high = numeric(&cfg["nozzle_temperature_range_high"][i])?;
        for key in ["nozzle_temperature", "nozzle_temperature_initial_layer"] {
            ensure!(
                low > 0. && high <= 300. && (low..=high).contains(&numeric(&cfg[key][i])?),
                "Kobra X 喷嘴温度超出所选耗材标注范围。"
            );
        }
        for key in ["textured_plate_temp", "textured_plate_temp_initial_layer"] {
            ensure!(
                (1.0..=100.0).contains(&numeric(&cfg[key][i])?),
                "Kobra X 纹理 PEI 板温度异常。"
            );
        }
    }
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spool(kind: &str, color: &str) -> (String, String) {
        (kind.into(), color.into())
    }

    #[test]
    fn kx_uses_vendor_scripts_and_ordered_spools() -> Result<()> {
        let src = json!({
            "nozzle_diameter":["0.4"], "layer_height":"0.16", "sparse_infill_density":"24%",
            "machine_start_gcode":"foreign", "machine_end_gcode":"foreign", "post_process":["foreign"],
            "filament_start_gcode":["foreign"], "nozzle_temperature":["299"], "curr_bed_type":"foreign"
        });
        let materials = [spool("PETG", "#FF0088"), spool("PLA", "#0088FF")];
        let cfg = config(&src, &materials, &json!({"wall_loops":3}))?;
        assert!(!cfg.to_string().contains("foreign"));
        assert!(
            cfg["machine_start_gcode"]
                .as_str()
                .unwrap()
                .starts_with("G9111 bedTemp=")
        );
        assert!(cfg["machine_end_gcode"].as_str().unwrap().contains("M84"));
        assert_eq!(cfg["nozzle_temperature"], json!(["230", "220"]));
        assert_eq!(
            cfg["nozzle_temperature_initial_layer"],
            json!(["230", "220"])
        );
        assert_eq!(cfg["curr_bed_type"], "Textured PEI Plate");
        assert_eq!(
            cfg["textured_plate_temp_initial_layer"],
            json!(["75", "60"])
        );
        assert_eq!(cfg["filament_colour"], json!(["#FF0088", "#0088FF"]));
        assert_eq!(cfg["filament_type"], json!(["PETG", "PLA"]));
        assert_eq!(cfg["layer_height"], "0.16");
        assert_eq!(cfg["sparse_infill_density"], "24%");
        assert_eq!(cfg["wall_loops"], "3");
        assert_eq!(cfg["label_objects"], "1");
        assert_eq!(cfg["enable_long_retraction_when_cut"], "0");
        assert_eq!(cfg["long_retractions_when_cut"], json!(["0"]));
        assert!(cfg.get("retraction_distances_when_cut").is_none());
        Ok(())
    }

    #[test]
    fn rejects_unsupported_materials_and_invalid_overrides() -> Result<()> {
        let src = json!({"nozzle_diameter":["0.4"]});
        let pla = [spool("PLA", "#FFFFFF")];
        for change in [
            json!({"layer_height":0.32}),
            json!({"nozzle_temperature":245}),
            json!({"machine_start_gcode":"foreign"}),
        ] {
            assert!(config(&src, &pla, &change).is_err());
        }
        for kind in ["ABS", "ASA", "PVA", "unknown"] {
            assert!(config(&src, &[spool(kind, "#000000")], &json!({})).is_err());
        }
        let tpu = [spool("TPU", "#666666"), spool("PLA", "#FFFFFF")];
        assert!(config(&src, &tpu, &json!({})).is_err());
        let cfg = config(&src, &tpu[..1], &json!({}))?;
        assert_eq!(cfg["nozzle_temperature_initial_layer"], json!(["215"]));
        assert_eq!(cfg["nozzle_temperature"], json!(["210"]));
        Ok(())
    }
}
