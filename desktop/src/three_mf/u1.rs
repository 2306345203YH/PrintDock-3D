//! Snapmaker Orca's Windows CLI can slice headlessly but crashes on --export-3mf
//! in 2.4.1. Reuse the single-plate archive and embed the completed G-code here.
use super::*;
use std::{
    collections::BTreeSet,
    env,
    io::{self, BufRead, BufWriter, Write},
    os::windows::process::CommandExt,
    path::PathBuf,
    ptr,
};
use windows_sys::{
    Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW},
    core::w,
};
use zip::{ZipWriter, write::SimpleFileOptions};

#[path = "u1/placement.rs"]
mod placement;
#[path = "u1/profile.rs"]
mod profile;

// Snapmaker Orca's persisted names differ from the translated labels.
pub const BED_TYPES: [&str; 3] = [
    "Textured PEI Plate",
    "High Temp Plate",
    "Graphic Effect Plate",
];

fn bed_temperature_key(bed: &str) -> Result<&'static str> {
    match bed {
        "Textured PEI Plate" => Ok("textured_plate_temp_initial_layer"),
        "High Temp Plate" => Ok("hot_plate_temp_initial_layer"),
        "Graphic Effect Plate" => Ok("graphic_effect_plate_temp_initial_layer"),
        _ => bail!("快造 U1 不支持所选打印板。"),
    }
}

fn installed() -> Option<PathBuf> {
    let mut value = [0u16; 32768];
    let mut size = std::mem::size_of_val(&value) as u32;
    // DisplayIcon is the executable path in Snapmaker's 32-bit installer registry entry.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\Snapmaker_Orca"),
            w!("DisplayIcon"),
            RRF_RT_REG_SZ,
            ptr::null_mut(),
            value.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 {
        return None;
    }
    let path = String::from_utf16(&value[..value.iter().position(|n| *n == 0)?]).ok()?;
    Some(PathBuf::from(path.trim_end_matches(",0").trim_matches('"')))
}

pub fn executable() -> Option<PathBuf> {
    let exe = "snapmaker-orca.exe";
    if let Some(root) = env::var_os("SNAPMAKER_ORCA_ROOT") {
        let path = PathBuf::from(root).join(exe);
        return (path.is_absolute() && path.is_file()).then_some(path);
    }
    installed()
        .filter(|p| p.is_absolute() && p.is_file())
        .or_else(|| {
            let path = PathBuf::from(env::var_os("ProgramFiles")?)
                .join("Snapmaker_Orca")
                .join(exe);
            path.is_file().then_some(path)
        })
}

#[derive(serde::Serialize, Debug)]
struct Tool {
    id: usize,
    material: String,
    color: String,
    tool: usize,
}

fn extruder(e: &Element, parent: usize) -> Result<usize> {
    // 0 is inherited in Studio and Orca. Objects without a setting use filament 1.
    match e.meta("extruder") {
        None | Some("0") => Ok(parent),
        Some(n) => Ok(n.parse()?),
    }
}

fn assign(settings: &mut Element, cfg: &Value, requested: Option<&[usize]>) -> Result<Vec<Tool>> {
    let mut ids = BTreeSet::new();
    for object in settings.tags("object") {
        let root = extruder(object, 1)?;
        if object.get_child("part").is_none() {
            ids.insert(root);
        }
        for part in object.tags("part") {
            ids.insert(extruder(part, root)?);
        }
    }
    ensure!(
        (1..=4).contains(&ids.len()),
        "此切片方式单盘最多可使用四种耗材，请选择部分对象。"
    );
    if let Some(map) = requested {
        ensure!(
            map.len() == ids.len()
                && map.iter().all(|t| *t < 4)
                && map.iter().collect::<HashSet<_>>().len() == map.len(),
            "每种耗材必须对应一个不同的 U1 打印头（T0 到 T3）。"
        );
    }
    let mut tools = Vec::new();
    for (i, id) in ids.into_iter().enumerate() {
        ensure!((1..=64).contains(&id), "不支持此耗材编号。");
        let material = cfg["filament_type"][id - 1]
            .as_str()
            .context("原工程缺少耗材类型。")?;
        let color = cfg["filament_colour"][id - 1]
            .as_str()
            .context("原工程缺少耗材颜色。")?;
        ensure!(
            color.starts_with('#')
                && matches!(color.len(), 7 | 9)
                && color[1..].bytes().all(|b| b.is_ascii_hexdigit()),
            "原工程的耗材颜色无效。"
        );
        tools.push(Tool {
            id,
            material: material.into(),
            color: color[..7].to_ascii_uppercase(),
            tool: requested.map_or(i, |m| m[i]),
        });
    }
    let target = |id| tools.iter().find(|t| t.id == id).map(|t| t.tool + 1);
    for obj in settings
        .children
        .iter_mut()
        .filter_map(XMLNode::as_mut_element)
        .filter(|e| e.name == "object")
    {
        let root = extruder(obj, 1)?;
        let first = match obj.get_child("part") {
            Some(part) => extruder(part, root)?,
            None => root,
        };
        let oid = target(root)
            .or_else(|| target(first))
            .context("无法匹配对象的耗材。")?;
        set_extruder(obj, oid);
        for part in obj
            .children
            .iter_mut()
            .filter_map(XMLNode::as_mut_element)
            .filter(|e| e.name == "part")
        {
            let id = target(extruder(part, root)?).context("无法匹配部件的耗材。")?;
            set_extruder(part, id);
        }
    }
    let plate = settings
        .get_mut_child("plate")
        .context("工程缺少打印盘。")?;
    plate.children.retain(|child| {
        !child.as_element().is_some_and(|e| {
            e.name == "metadata"
                && e.attr("key").is_ok_and(|k| {
                    k.starts_with("filament_map") || k.ends_with("filament_sequence")
                })
        })
    });
    Ok(tools)
}

fn set_extruder(e: &mut Element, n: usize) {
    e.children.retain(|c| {
        !c.as_element()
            .is_some_and(|m| m.name == "metadata" && m.attr("key").ok() == Some("extruder"))
    });
    let mut tag = Element::new("metadata");
    tag.attributes.insert("key".into(), "extruder".into());
    tag.attributes.insert("value".into(), n.to_string());
    e.children.insert(0, XMLNode::Element(tag));
}

fn check_overrides(element: &Element) -> Result<()> {
    for key in ["key", "opt_key"] {
        if let Some(value) = element.attributes.get(key) {
            ensure!(
                !value.contains("gcode") && value != "post_process",
                "无法安全转换带局部脚本的工程。"
            );
        }
    }
    for child in element.children.iter().filter_map(XMLNode::as_element) {
        check_overrides(child)?;
    }
    Ok(())
}

fn write_input(
    mut src: Package,
    dest: &Path,
    settings: &Element,
    profile: &Value,
    model: Option<&Element>,
) -> Result<()> {
    check_overrides(settings)?;
    let ranges = "Metadata/layer_config_ranges.xml";
    if src.index_for_name(ranges).is_some() {
        check_overrides(&xml(&mut src, ranges)?)?;
    }
    let mut out = ZipWriter::new(BufWriter::new(File::create_new(dest)?));
    for i in 0..src.len() {
        let file = src.by_index(i)?;
        if file.name() == MODEL
            && let Some(updated) = model
        {
            out.start_file(MODEL, SimpleFileOptions::default())?;
            updated.write(&mut out)?;
        } else if !matches!(file.name(), OBJECTS | CONFIG) {
            out.raw_copy_file(file)?;
        }
    }
    out.start_file(OBJECTS, SimpleFileOptions::default())?;
    settings.write(&mut out)?;
    out.start_file(CONFIG, SimpleFileOptions::default())?;
    serde_json::to_writer(&mut out, profile)?;
    out.finish()?.flush()?;
    Ok(())
}

fn run(work: &Path, exe: &Path, selections: &[Pick], export: Option<&str>) -> Result<()> {
    let reference = export == Some("reference");
    let data = work.join("data");
    fs::create_dir_all(&data)?;
    let mut cmd = Command::new(exe);
    cmd.current_dir(work)
        .env("APPDATA", &data)
        .env("LOCALAPPDATA", &data)
        .env("TMP", work)
        .env("TEMP", work)
        .arg("--datadir")
        .arg(&data)
        .args([
            "--debug",
            "1",
            "--allow-newer-file",
            "--arrange",
            if selections.is_empty() || reference {
                "0"
            } else {
                "1"
            },
        ])
        .arg("--outputdir")
        .arg(work);
    if let Some(dir) = export {
        cmd.arg("--export-stls").arg(work.join(dir));
    }
    if !reference {
        cmd.args(["--slice", "1"]);
    }
    if !reference && selections.iter().any(|o| o.id.contains(':')) {
        cmd.arg("--ensure-on-bed");
    }
    let mut child = cmd
        .arg(work.join("input.3mf"))
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("无法启动 Snapmaker Orca。")?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            if status.code() == Some(-21) && !selections.is_empty() {
                bail!("无法将所选零件自动排入同一盘，请减少数量或分盘切片。");
            }
            ensure!(
                status.success(),
                "Snapmaker Orca 切片失败（{}），请检查排盘、耗材或分件。",
                status
            );
            return Ok(());
        }
        if start.elapsed() > Duration::from_secs(600) {
            child.kill()?;
            child.wait()?;
            bail!("切片超过十分钟，已停止。")
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn seconds(s: &str) -> Result<u64> {
    let mut total = 0u64;
    for part in s.split_whitespace() {
        let (n, unit) = part
            .split_at_checked(part.len() - 1)
            .context("预计时间格式无效。")?;
        let factor = match unit {
            "s" => 1,
            "m" => 60,
            "h" => 3600,
            "d" => 86400,
            _ => bail!("预计时间格式无效。"),
        };
        total += n.parse::<u32>()? as u64 * factor;
    }
    ensure!(total > 0, "预计时间无效。");
    Ok(total)
}

fn check(path: &Path, tools: &[Tool], expected: usize, profile: &Value) -> Result<Value> {
    let kx = profile["printer_model"] == kx::MODEL;
    let machine = if kx { kx::MODEL } else { "Snapmaker U1" };
    let channels = if kx { tools.len() } else { 4 };
    let bed = profile["curr_bed_type"]
        .as_str()
        .context("工程未指定打印板。")?;
    let bed_key = bed_temperature_key(bed)?;
    let mut wait_temp = None;
    let mut meta = HashMap::new();
    let mut start = false;
    let mut end = false;
    let mut complete = false;
    let mut bed_off = false;
    let mut nozzle_off = false;
    let mut selected = HashSet::new();
    let mut objects = HashSet::new();
    let file = File::open(path).context("Snapmaker Orca 未生成 G-code。")?;
    ensure!(
        file.metadata()?.len() <= 512 * 1024 * 1024,
        "切片超过上限 512 MiB。"
    );
    for line in BufReader::new(file).lines() {
        let line = line?;
        let code = line.trim();
        let command = code.split_once(';').map_or(code, |(cmd, _)| cmd.trim_end());
        if kx
            && matches!(
                command.split_whitespace().next(),
                Some("PRINT_START" | "PRINT_END" | "M620" | "M621" | "M1002")
            )
        {
            bail!("Kobra X 切片含其他机型的指令。")
        }
        match code {
            "PRINT_START" => start = true,
            "PRINT_END" => end = true,
            _ if kx && code.starts_with("G9111 ") => {
                ensure!(!start, "Kobra X 重复启动指令。");
                wait_temp = Some(kx::startup(code, profile)?);
                start = true;
            }
            _ if kx && start && command == "M140 S0" => bed_off = true,
            _ if kx && start && command == "M104 S0" => nozzle_off = true,
            _ if kx && command == "M84" && bed_off && nozzle_off => end = true,
            "; CONFIG_BLOCK_END" => complete = true,
            _ if !kx && code.starts_with("M190 S") && wait_temp.is_none() => {
                let temperature = code["M190 S".len()..]
                    .split_whitespace()
                    .next()
                    .context("U1 热床指令缺少目标温度。")?;
                wait_temp = Some(temperature.parse::<f64>()?);
            }
            _ if code.starts_with("EXCLUDE_OBJECT_START NAME=") => {
                objects.insert(code.to_owned());
            }
            _ if code.starts_with('T')
                && code.as_bytes().get(1).is_some_and(u8::is_ascii_digit) =>
            {
                selected.insert(
                    code[1..]
                        .split_whitespace()
                        .next()
                        .context("缺少打印头编号。")?
                        .parse::<usize>()?,
                );
            }
            _ => {}
        }
        if let Some((key, value)) = code.strip_prefix("; ").and_then(|v| v.split_once(" = "))
            && (key == bed_key
                || matches!(
                    key,
                    "filament used [g]"
                        | "print_bed_size"
                        | "filament used [mm]"
                        | "estimated printing time (normal mode)"
                        | "filament_colour"
                        | "filament_type"
                        | "printer_model"
                        | "nozzle_diameter"
                        | "gcode_flavor"
                        | "curr_bed_type"
                        | "first_layer_bed_temperature"
                        | "first_layer_height"
                ))
        {
            meta.insert(key.to_owned(), value.to_owned());
        }
    }
    ensure!(
        objects.len() == expected,
        "{machine} 实际切片对象数量为 {}，应为 {expected}，请减少份数或检查排盘。",
        objects.len()
    );
    let field = |key: &str| {
        meta.get(key)
            .with_context(|| format!("{machine} 切片缺少 {key}。"))
    };
    ensure!(
        start
            && end
            && complete
            && (!kx || field("print_bed_size")? == "260,260")
            && field("printer_model")? == machine
            && field("gcode_flavor")? == "klipper"
            && field("nozzle_diameter")? == if kx { "0.4" } else { "0.4,0.4,0.4,0.4" },
        "{machine} 切片启停指令、机型或喷嘴校验失败。"
    );
    let nums = |key: &str| -> Result<Vec<f64>> {
        let values = field(key)?
            .split(',')
            .map(|v| v.trim().parse::<f64>())
            .collect::<std::result::Result<Vec<_>, _>>()?;
        ensure!(
            values.len() == channels && values.iter().all(|n| n.is_finite() && *n >= 0.),
            "{machine} 切片参数 {key} 的通道数量或数值无效。"
        );
        Ok(values)
    };
    let bed_temp = field("first_layer_bed_temperature")?.parse::<f64>()?;
    let height = field("first_layer_height")?.parse::<f64>()?;
    let bed_temps = nums(bed_key)?;
    ensure!(
        field("curr_bed_type")? == bed
            && wait_temp == Some(bed_temp)
            && tools.iter().any(|t| bed_temps[t.tool] == bed_temp)
            && height == numeric(&profile["initial_layer_print_height"])?,
        "{machine} 实际打印板、热床指令或首层高度与切片配置不符。"
    );
    for t in tools {
        ensure!(
            bed_temps[t.tool] == numeric(&profile[bed_key][t.tool])?,
            "{machine} T{} 的首层床温与所选打印板不符。",
            t.tool
        );
    }
    let usage = nums("filament used [mm]")?;
    let grams = nums("filament used [g]")?.iter().sum::<f64>();
    let seconds = seconds(field("estimated printing time (normal mode)")?)?;
    let colors = field("filament_colour")?.split(';').collect::<Vec<_>>();
    let materials = field("filament_type")?.split(';').collect::<Vec<_>>();
    if kx && channels == 1 && selected.is_empty() {
        // A single-extruder KX slice needs no tool change command.
        selected.insert(0);
    }
    ensure!(
        usage.iter().filter(|v| **v > 0.).count() == tools.len()
            && selected.len() == tools.len()
            && tools.iter().all(|t| selected.contains(&t.tool)
                && usage[t.tool] > 0.
                && materials.get(t.tool) == Some(&t.material.as_str())
                && colors.get(t.tool) == Some(&t.color.as_str())),
        "{machine} 实际耗材或颜色与所选映射不一致，请检查涂色、支撑或耗材分配。"
    );
    let material = tools
        .iter()
        .map(|t| t.material.as_str())
        .collect::<Vec<_>>()
        .join(" / ");
    Ok(
        json!({"grams":(grams*100.).round()/100.,"seconds":seconds,"tools":tools,"print_material":material,"printable":true,
            "bed_type":bed,"first_layer_bed_temp":bed_temp,"first_layer_height":height}),
    )
}

// The original project can use sparse filament IDs. The generated KX plate
// assigns them consecutively, and only those indices can be sent to the feeder.
pub fn kx_materials(path: &Path, gcode: Option<&Path>) -> Result<Vec<Filament>> {
    let mut archive = open(path)?;
    let cfg = config(&mut archive)?;
    ensure!(
        cfg["printer_model"] == kx::MODEL
            && cfg["nozzle_diameter"] == json!(["0.4"])
            && cfg["curr_bed_type"] == "Textured PEI Plate"
            && cfg["gcode_flavor"] == "klipper",
        "请先用 Kobra X 0.4 mm 配置重新切片"
    );
    let mut settings = xml(&mut archive, OBJECTS)?;
    ensure!(settings.tags("plate").count() == 1, "KX 直发需要单盘切片");
    let tools = assign(&mut settings, &cfg, None)?;
    ensure!(
        cfg["filament_type"]
            .as_array()
            .is_some_and(|a| a.len() == tools.len())
            && tools.iter().all(|t| t.id == t.tool + 1
                && (matches!(t.material.as_str(), "PLA" | "PETG")
                    || (t.material == "TPU" && tools.len() == 1))),
        "KX 切片的材料或通道不受支持"
    );
    if let Some(file) = gcode {
        let count = settings
            .get_child("plate")
            .context("KX 缺少打印盘")?
            .tags("model_instance")
            .count();
        ensure!(count > 0, "KX 切片没有打印对象");
        check(file, &tools, count, &cfg)?;
    }
    Ok(tools
        .into_iter()
        .map(|t| Filament {
            id: t.id,
            material: t.material,
            color: t.color,
        })
        .collect())
}

pub enum Target<'a> {
    U1 {
        tool_map: Option<&'a [usize]>,
        bed_type: Option<&'a str>,
    },
    Kx,
}

pub fn build(
    source: &Path,
    work: &Path,
    orca: &Path,
    plate: usize,
    selections: &[Pick],
    changes: &Value,
    target: Target<'_>,
) -> Result<(Value, Value)> {
    let work = std::path::absolute(work)?;
    let selected = work.join("selected.3mf");
    let input = work.join("input.3mf");
    let gcode = work.join("plate_1.gcode");
    let output = work.join("result.3mf");
    ensure!(!gcode.exists() && !output.exists(), "请使用独立切片目录。");
    let mut src = open(source)?;
    let mut cfg = config(&mut src)?;
    let count = edit::prepare(&mut src, &selected, plate, selections, &mut cfg)?;
    ensure!(
        selections.is_empty() || count == selections.iter().map(|o| o.copies).sum::<usize>(),
        "新盘中实际对象数量与指定份数不同。"
    );
    let mut prepared = open(&selected)?;
    let mut settings = xml(&mut prepared, OBJECTS)?;
    let (tools, profile, machine, notice) = match target {
        Target::U1 { tool_map, bed_type } => {
            let tools = assign(&mut settings, &cfg, tool_map)?;
            let mut profile = profile::config(orca, &cfg, &tools, changes)?;
            profile["curr_bed_type"] = json!(bed_type.unwrap_or(BED_TYPES[0]));
            (
                tools,
                profile,
                "Snapmaker U1",
                "已用 U1 0.4 mm 喷嘴和通用耗材配置切片，请核对各打印头的耗材和颜色。",
            )
        }
        Target::Kx => {
            let tools = assign(&mut settings, &cfg, None)?;
            let materials = tools
                .iter()
                .map(|t| (t.material.clone(), t.color.clone()))
                .collect::<Vec<_>>();
            let profile = kx::config(&cfg, &materials, changes)?;
            (tools, profile, kx::MODEL, kx::NOTICE)
        }
    };
    let bed_key = bed_temperature_key(
        profile["curr_bed_type"]
            .as_str()
            .context("机型配置缺少打印板")?,
    )?;
    for t in &tools {
        ensure!(
            numeric(&profile[bed_key][t.tool])? > 0.,
            "{machine} 所选打印板不支持 {}，请更换打印板或耗材。",
            t.material
        );
    }
    let labels = (!selections.is_empty())
        .then(|| placement::labels(&settings))
        .flatten();
    write_input(
        prepared,
        &input,
        labels.as_ref().unwrap_or(&settings),
        &profile,
        None,
    )?;
    let capture = labels.is_some() && run(&work, orca, selections, Some("reference")).is_ok();
    run(&work, orca, selections, capture.then_some("arranged"))?;
    let mut stats = check(&gcode, &tools, count, &profile)?;
    let mut job_settings = super::settings(&profile)?;
    for key in FILAMENT {
        job_settings[key] = json!(numeric(&profile[key][tools[0].tool])?);
    }
    stats["settings"] = job_settings;
    let mut warning = notice.to_owned();
    if selections.is_empty() {
        fs::rename(input, &output)?;
    } else {
        let mut source = open(&selected)?;
        let model = if capture {
            placement::placed(&work, xml(&mut source, MODEL)?).ok()
        } else {
            None
        };
        if model.is_none() {
            warning.push_str(" 未取得可验证的模型排布，下载工程的模型可能仍在原位。打印与路径预览使用已排盘的 G-code。");
        }
        write_input(source, &output, &settings, &profile, model.as_ref())?;
    }
    let file = File::options().read(true).write(true).open(&output)?;
    let mut zip = ZipWriter::new_append(file)?;
    zip.start_file(
        "Metadata/plate_1.gcode",
        SimpleFileOptions::default().compression_level(Some(2)),
    )?;
    io::copy(&mut BufReader::new(File::open(&gcode)?), &mut zip)?;
    zip.finish()?.flush()?;
    let info = inspect(&output)?;
    ensure!(
        info["machine"] == machine
            && info["plates"][0]["objects"]
                .as_array()
                .context("切片工程缺少对象。")?
                .iter()
                .filter_map(|o| o["count"].as_u64())
                .sum::<u64>()
                == count as u64,
        "{machine} 工程内容或数量不符。"
    );
    stats["warning"] = json!(warning);
    Ok((info, stats))
}

#[cfg(test)]
#[path = "u1/tests.rs"]
mod tests;
