//! Resolve the vendor's inheritance tree locally. Never copy startup, shutdown,
//! filament, or tool-change scripts from an imported project to a different printer.
use super::*;

const MACHINE: &str = "Snapmaker U1 (0.4 nozzle)";
const PROCESS_NAME: &str = "0.20mm Standard @Snapmaker U1 (0.4 nozzle)";

fn load(dir: &Path, name: &str) -> Result<Value> {
    let mut merged = json!({});
    let mut current = name.to_owned();
    let mut seen = HashSet::new();
    loop {
        ensure!(
            !current.contains(['/', '\\', ':']) && seen.insert(current.clone()),
            "Snapmaker 配置继承异常。"
        );
        let file = dir.join(format!("{current}.json"));
        let data = fs::read_to_string(&file)
            .with_context(|| format!("未安装 Snapmaker 配置 {current}。"))?;
        let profile: Value = serde_json::from_str(data.trim_start_matches('\u{feff}'))
            .with_context(|| format!("配置 {current} 格式错误。"))?;
        for (key, value) in profile.as_object().context("Snapmaker 配置格式错误。")? {
            if merged.get(key).is_some()
                || matches!(
                    key.as_str(),
                    "name"
                        | "type"
                        | "inherits"
                        | "version"
                        | "instantiation"
                        | "from"
                        | "setting_id"
                        | "compatible_printers"
                        | "compatible_printers_condition"
                        | "compatible_prints"
                        | "compatible_prints_condition"
                        | "description"
                        | "renamed_from"
                )
            {
                continue;
            }
            merged[key] = match value {
                Value::String(s) if key.contains("gcode") => json!(s.replace("\\n", "\n")),
                value => value.clone(),
            };
        }
        match profile["inherits"].as_str() {
            Some(parent) if !parent.is_empty() => current = parent.to_owned(),
            _ => break,
        }
    }
    Ok(merged)
}

fn filament(root: &Path, name: &str) -> Result<Value> {
    ensure!(
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "不支持此耗材类型。"
    );
    let p = load(root, &format!("Generic {name}"))?;
    ensure!(
        p["filament_type"][0] == name,
        "未找到与 {name} 相符的 U1 耗材配置。"
    );
    Ok(p)
}

pub(super) fn config(exe: &Path, src: &Value, tools: &[Tool], changes: &Value) -> Result<Value> {
    let root = exe
        .parent()
        .context("找不到 Snapmaker Orca 目录。")?
        .join("resources/profiles/Snapmaker");
    let nozzles = src["nozzle_diameter"]
        .as_array()
        .context("工程未指定喷嘴。")?;
    ensure!(
        !nozzles.is_empty() && nozzles.iter().all(|v| numeric(v).ok() == Some(0.4)),
        "当前 U1 配置为 0.4 mm，原工程喷嘴不匹配，请先转换喷嘴。"
    );
    let mut cfg = load(&root.join("machine"), MACHINE)?;
    ensure!(
        cfg["printer_model"] == "Snapmaker U1"
            && cfg["gcode_flavor"] == "klipper"
            && cfg["nozzle_diameter"] == json!(vec!["0.4"; 4]),
        "本机 U1 机型配置异常。"
    );
    let process = load(&root.join("process"), PROCESS_NAME)?;
    for (key, value) in process.as_object().context("无法读取 U1 工艺配置。")? {
        cfg[key] = value.clone();
    }
    cfg["printer_settings_id"] = json!(MACHINE);
    cfg["print_settings_id"] = json!(PROCESS_NAME);
    cfg["single_extruder_multi_material"] = json!("0");
    cfg["version"] = json!("2.4.1");
    cfg["different_settings_to_system"] = json!(vec![""; 6]);
    cfg["inherits_group"] = json!(vec![""; 6]);
    cfg["flush_volumes_matrix"] = json!(vec!["0"; 16]);
    cfg["flush_volumes_vector"] = json!(vec!["0"; 8]);
    cfg["enable_prime_tower"] = json!(if tools.len() > 1 { "1" } else { "0" });
    cfg["wipe_tower_x"] = json!("13");
    cfg["wipe_tower_y"] = json!("165");

    // For a foreign machine, keep geometry, colour assignments and compatible
    // process parameters only. All temperatures come from the U1 filament profiles.
    let source = settings(src)?;
    let mut values = json!({});
    for key in PROCESS {
        if !source[key].is_null() {
            values[key] = source[key].clone();
        }
    }
    for key in [
        "enable_support",
        "support_type",
        "support_threshold_angle",
        "support_on_build_plate_only",
    ] {
        if src[key].is_string() {
            cfg[key] = src[key].clone();
        }
    }
    let mut presets = Vec::new();
    for t in tools {
        let mut p = filament(&root.join("filament"), &t.material)?;
        p["filament_colour"] = json!([t.color]);
        p["filament_settings_id"] = json!([format!("Generic {}", t.material)]);
        if src["printer_model"] == "Snapmaker U1" {
            for k in FILAMENT {
                let v = &src[k][t.id - 1];
                if !v.is_null() && v != "nil" {
                    let n = numeric(v)?;
                    validate_settings(&json!({(k):n}))?;
                    if k == "nozzle_temperature" {
                        ensure!(
                            n >= numeric(&p["nozzle_temperature_range_low"][0])?
                                && n <= numeric(&p["nozzle_temperature_range_high"][0])?,
                            "原工程喷嘴温度超出 U1 耗材配置范围。"
                        );
                    }
                    p[k] = json!([n.to_string()]);
                }
            }
        }
        presets.push(p);
    }
    for key in presets[0].as_object().context("U1 耗材配置无效。")?.keys() {
        if !presets[0][key].is_array() {
            continue;
        }
        let mut fields = vec![presets[0][key][0].clone(); 4];
        for (tool, preset) in tools.iter().zip(&presets) {
            fields[tool.tool] = preset[key]
                .get(0)
                .context("不同材料的 U1 配置不兼容。")?
                .clone();
        }
        cfg[key] = json!(fields);
    }
    for (key, value) in changes.as_object().context("工艺预设无效。")? {
        values[key] = value.clone();
    }
    // edit::apply_settings targets the first material. During a remap that
    // material may sit on another physical head, so swap its slots temporarily.
    let head = tools[0].tool;
    let swap = |cfg: &mut Value| {
        for key in FILAMENT.into_iter().chain([
            "nozzle_temperature_range_low",
            "nozzle_temperature_range_high",
        ]) {
            let slots = cfg[key]
                .as_array_mut()
                .filter(|slots| slots.len() == 4)
                .context("U1 耗材参数不完整。")?;
            slots.swap(0, head);
        }
        Ok::<_, anyhow::Error>(())
    };
    swap(&mut cfg)?;
    edit::apply_settings(&mut cfg, &values)?;
    swap(&mut cfg)?;
    let height = numeric(&cfg["layer_height"])?;
    ensure!(
        height >= numeric(&cfg["min_layer_height"][0])?
            && height <= numeric(&cfg["max_layer_height"][0])?,
        "原工程层高超出 U1 喷嘴支持范围。"
    );
    Ok(cfg)
}
