//! Normalize mesh downloads using Studio's installed profiles and official CLI.
//! Studio does not follow "inherits" or "include" when loading standalone JSON.
use super::*;
use std::{
    io::{self, Write},
    path::PathBuf,
};

pub const MODELS: &[&str] = &[
    "Bambu Lab A1",
    "Bambu Lab A1 mini",
    "Bambu Lab A2L",
    "Bambu Lab P2S",
    "Bambu Lab P3C",
];

fn preset(dir: &Path, name: &str, depth: u8) -> Result<Value> {
    ensure!(
        depth < 12 && !name.is_empty() && !name.contains(['/', '\\', ':']),
        "Studio 配置引用无效"
    );
    let data = fs::read_to_string(dir.join(format!("{name}.json")))
        .with_context(|| format!("本机 Studio 缺少 {name} 配置"))?;
    let src: Value = serde_json::from_str(data.trim_start_matches('\u{feff}'))?;
    let mut result = serde_json::Map::new();
    for dep in src
        .get("inherits")
        .into_iter()
        .chain(src["include"].as_array().into_iter().flatten())
    {
        let mut parent = preset(dir, dep.as_str().context("配置名称无效")?, depth + 1)?;
        result.append(parent.as_object_mut().context("配置格式无效")?);
    }
    result.extend(src.as_object().context("配置格式无效")?.clone());
    result.remove("inherits");
    result.remove("include");
    Ok(Value::Object(result))
}

fn normalize(
    work: &Path,
    studio: &Path,
    src: &Path,
    model: &str,
    material: &str,
) -> Result<PathBuf> {
    ensure!(
        MODELS.contains(&model) && matches!(material, "PLA" | "PETG"),
        "不支持此拓竹机型或耗材的转换"
    );
    let root = studio
        .parent()
        .context("Studio 路径无效")?
        .join("resources/profiles/BBL");
    let mut machine = preset(&root.join("machine"), &format!("{model} 0.4 nozzle"), 0)?;
    ensure!(
        machine["printer_model"] == model
            && machine["nozzle_diameter"] == json!(["0.4"])
            && machine["machine_start_gcode"]
                .as_str()
                .is_some_and(|v| !v.is_empty())
            && machine["machine_end_gcode"]
                .as_str()
                .is_some_and(|v| !v.is_empty()),
        "Studio 机型、喷嘴或启停配置不完整"
    );
    machine["curr_bed_type"] = json!("Textured PEI Plate");
    // Studio populates P3C slots when slicing a mesh, but omits them on a
    // project-only export. Carry the installed standard profile into the 3MF.
    if model == "Bambu Lab P3C" {
        let n = machine["extruder_max_nozzle_count"][0]
            .as_str()
            .context("P3C 配置缺少喷嘴槽数量")?
            .parse::<usize>()?;
        ensure!(
            (1..=16).contains(&n) && machine["default_nozzle_volume_type"][0] == "Standard",
            "无法确认 P3C 标准喷嘴配置"
        );
        machine["extruder_nozzle_count"] = json!([n.to_string()]);
        machine["extruder_nozzle_diameter"] = json!(vec!["0.4"; n]);
        machine["extruder_nozzle_volume_type"] = json!(vec!["Standard"; n]);
        machine["extruder_nozzle_slot"] = json!((0..n).map(|i| i.to_string()).collect::<Vec<_>>());
        machine["extruder_nozzle_stats"] = json!([format!("Standard#{n}")]);
    }
    let default = machine["default_print_profile"]
        .as_str()
        .context("缺少默认工艺")?;
    let family = default
        .strip_prefix("0.20mm Standard @BBL ")
        .context("未找到标准工艺")?;
    let process = preset(&root.join("process"), default, 0)?;
    let filament = preset(
        &root.join("filament"),
        &format!("Generic {material} @BBL {family}"),
        0,
    )?;
    for (file, profile) in [
        ("machine", &machine),
        ("process", &process),
        ("filament", &filament),
    ] {
        serde_json::to_writer(
            File::create_new(work.join(format!("{file}.json")))?,
            profile,
        )?;
    }
    let mut cmd = Command::new(studio);
    cmd.current_dir(work)
        .env("TEMP", work)
        .env("TMP", work)
        .args([
            "--debug",
            "1",
            "--arrange",
            "1",
            "--ensure-on-bed",
            "--load-settings",
            "machine.json;process.json",
            "--load-filaments",
            "filament.json",
            "--export-3mf",
            "result.3mf",
        ])
        .arg(src);
    run_studio(work, cmd)?;
    let path = work.join("result.3mf");
    let mut z = open(&path)?;
    let cfg = config(&mut z)?;
    ensure!(
        cfg["printer_model"] == model
            && cfg["nozzle_diameter"] == json!(["0.4"])
            && cfg["filament_type"] == json!([material])
            && cfg["curr_bed_type"] == "Textured PEI Plate"
            && numeric(&cfg["textured_plate_temp_initial_layer"][0])? > 0.
            && ["printable_area", "machine_start_gcode", "machine_end_gcode"]
                .iter()
                .all(|k| cfg[*k] == machine[*k]),
        "导出机型、打印板、耗材或启动配置不匹配，请在 Studio 核对"
    );
    let info = inspect(&path)?;
    ensure!(
        info["editable"] == true && info["plates"].as_array().is_some_and(|p| p.len() == 1),
        "无法排成一盘，请检查模型尺寸或减少件数"
    );
    Ok(path)
}

pub fn is_plain(path: &Path) -> Result<bool> {
    let z = open(path)?;
    Ok(z.index_for_name(CONFIG).is_none()
        && z.index_for_name(OBJECTS).is_none()
        && z.file_names().all(|name| {
            let n = name.to_ascii_lowercase();
            !n.starts_with("metadata/")
                || n.ends_with('/')
                || n.ends_with(".png")
                || n.ends_with(".jpg")
        }))
}

pub fn convert(path: &Path, work: &Path, studio: &Path, stl: bool) -> Result<PathBuf> {
    let input = work.join(if stl { "model.stl" } else { "model.3mf" });
    if stl {
        let mut file = File::open(path)?;
        let mut head = [0; 84];
        file.read_exact(&mut head).context("STL 文件过短")?;
        let n = u32::from_le_bytes(head[80..].try_into()?);
        ensure!(
            (n > 0 && file.metadata()?.len() == 84 + 50 * u64::from(n))
                || (head.starts_with(b"solid") && !head.contains(&0)),
            "无效的 STL 文件，请检查下载内容"
        );
        fs::copy(path, &input)?;
    } else {
        // Only retain standard geometry, never import embedded machine commands.
        let mut z = open(path)?;
        let mut out = zip::ZipWriter::new(File::create_new(&input)?);
        for i in 0..z.len() {
            let mut item = z.by_index(i)?;
            let name = item.name();
            if name == TYPES
                || name == "_rels/.rels"
                || (name.starts_with("3D/")
                    && (name.ends_with(".model") || name.ends_with(".rels")))
            {
                out.start_file(name, zip::write::SimpleFileOptions::default())?;
                let limit = item.size();
                ensure!(
                    io::copy(&mut (&mut item).take(limit + 1), &mut out)? == limit,
                    "模型长度异常"
                );
            }
        }
        out.finish()?.flush()?;
    }
    normalize(work, studio, &input, "Bambu Lab A1", "PLA")
}

pub fn retarget(
    source: &Path,
    work: &Path,
    studio: &Path,
    plate: usize,
    picks: &[Pick],
    model: &str,
) -> Result<PathBuf> {
    let mut src = open(source)?;
    let mut cfg = config(&mut src)?;
    ensure!(
        cfg["filament_type"]
            .as_array()
            .is_some_and(|a| a.len() == 1),
        "跨拓竹机型暂支持单耗材 PLA 或 PETG，请用对应机型的多色配置"
    );
    let input = work.join("selected.3mf");
    let count = edit::prepare(&mut src, &input, plate, picks, &mut cfg)?;
    let output = normalize(
        work,
        studio,
        &input,
        model,
        cfg["filament_type"][0].as_str().context("缺少耗材类型")?,
    )?;
    let info = inspect(&output)?;
    let actual = info["plates"][0]["objects"]
        .as_array()
        .context("找不到导出的模型")?
        .iter()
        .filter_map(|item| item["count"].as_u64())
        .sum::<u64>();
    ensure!(actual == count as u64, "转换机型后对象数量不符，已停止");
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolves_both_inheritance_and_script_includes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for (k, v) in [
            ("common", json!({"area":256,"key":1})),
            ("start", json!({"code":"G28"})),
            (
                "model",
                json!({"inherits":"common","include":["start"],"key":2}),
            ),
            ("invalid", json!({"inherits":"invalid"})),
        ] {
            fs::write(dir.path().join(format!("{k}.json")), v.to_string())?;
        }
        assert_eq!(
            preset(dir.path(), "model", 0)?,
            json!({"area":256,"code":"G28","key":2})
        );
        assert!(preset(dir.path(), "invalid", 0).is_err());
        assert!(preset(dir.path(), "../invalid", 0).is_err());
        Ok(())
    }
}
