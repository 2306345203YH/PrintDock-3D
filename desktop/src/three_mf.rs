//! Studio-specific 3MF archive handling. Geometry stays in the original 3D/Objects files.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{BufReader, Read, Seek, SeekFrom},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use xml::reader::{EventReader, XmlEvent};
use xmltree::{Element, XMLNode};
use zip::{CompressionMethod, ZipArchive};

#[path = "three_mf/edit.rs"]
mod edit;
pub mod kx;
pub mod mesh;
pub mod pick;
#[cfg(test)]
#[path = "three_mf/tests.rs"]
mod tests;
pub mod u1;

const MODEL: &str = "3D/3dmodel.model";
const OBJECTS: &str = "Metadata/model_settings.config";
const CONFIG: &str = "Metadata/project_settings.config";
const TYPES: &str = "[Content_Types].xml";
const MAX_METADATA: u64 = 16 * 1024 * 1024;
const FILAMENT: [&str; 3] = [
    "nozzle_temperature",
    "filament_flow_ratio",
    "filament_max_volumetric_speed",
];
const PROCESS: [&str; 3] = ["layer_height", "wall_loops", "sparse_infill_density"];
type Package = ZipArchive<BufReader<File>>;

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize, PartialEq)]
pub struct Pick {
    pub id: String,
    pub copies: usize,
}

// An empty list passed to the slicer means the original whole plate.
pub fn validate_picks(picks: &[Pick]) -> Result<()> {
    let mut ids = HashSet::new();
    let mut total = 0;
    for pick in picks {
        ensure!(
            (1..=50).contains(&pick.copies),
            "每种零件的数量应为 1 到 50"
        );
        total += pick.copies;
        ensure!(total <= 50, "一个新盘最多选择 50 件，请减少数量");
        ensure!(
            !pick.id.is_empty() && ids.insert(pick.id.as_str()),
            "零件编号为空或重复"
        );
    }
    for id in &ids {
        if let Some((parent, _)) = id.split_once(':') {
            ensure!(!ids.contains(parent), "不能同时选择整个组合体和它的子部件");
        }
    }
    Ok(())
}

fn open(path: &Path) -> Result<Package> {
    let mut z = ZipArchive::new(BufReader::new(File::open(path)?))
        .context("无法打开 3MF 压缩包，请上传完整的工程文件。")?;
    ensure!(z.len() <= 4096, "工程条目过多。");
    // zip 2.x silently replaces duplicate names. Check the central directory
    // count too, so Studio and this reader see the same project settings.
    let mut file = File::open(path)?;
    let mut footer = [0u8; 12];
    file.seek(SeekFrom::End(-22 - z.comment().len() as i64))?;
    file.read_exact(&mut footer)?;
    ensure!(
        &footer[..4] == b"PK\x05\x06"
            && u16::from_le_bytes([footer[10], footer[11]]) as usize == z.len(),
        "压缩包存在重复文件或目录异常。"
    );
    let mut names = HashSet::new();
    let mut total = 0u128;
    for i in 0..z.len() {
        let entry = z.by_index_raw(i)?;
        total += entry.size() as u128;
        ensure!(total <= 1536 * 1024 * 1024, "工程解压后超过 1.5 GB。");
        let name = entry.name().trim_end_matches('/').to_lowercase();
        ensure!(
            !entry.encrypted()
                && !entry.is_symlink()
                && matches!(
                    entry.compression(),
                    CompressionMethod::Stored | CompressionMethod::Deflated
                )
                && !name.contains([':', '\\', '\0'])
                && !name
                    .split('/')
                    .any(|s| s.is_empty() || s.ends_with(['.', ' ']))
                && names.insert(name),
            "压缩包包含无效路径、重复文件、加密或不支持的压缩方式。"
        );
    }
    ensure!(
        z.index_for_name(MODEL).is_some() && z.index_for_name(TYPES).is_some(),
        "缺少 3MF 模型或内容类型声明。"
    );
    Ok(z)
}

fn small(z: &mut Package, path: &str) -> Result<Vec<u8>> {
    let entry = z
        .by_name(path)
        .with_context(|| format!("工程缺少 {path}"))?;
    let size = entry.size();
    ensure!(
        size <= MAX_METADATA,
        "工程元数据或预览图过大，请在 Studio 重新保存。"
    );
    let mut data = Vec::with_capacity(size as usize);
    entry.take(size + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 == size, "工程条目大小异常。");
    Ok(data)
}

pub fn thumbnail(path: &Path, plate: usize) -> Result<Vec<u8>> {
    let mut z = open(path)?;
    let png = small(&mut z, &format!("Metadata/plate_{plate}.png"))?;
    ensure!(png.starts_with(b"\x89PNG\r\n\x1a\n"), "无效预览图。");
    Ok(png)
}

pub fn validate_settings(changes: &Value) -> Result<()> {
    let fields = changes.as_object().context("预设应为 JSON 对象。")?;
    ensure!(!fields.is_empty(), "至少填写一个预设参数。");
    for (key, value) in fields {
        let (min, max, integer) = match key.as_str() {
            "layer_height" => (0.04, 0.6, false),
            "wall_loops" => (1., 20., true),
            "sparse_infill_density" => (0., 100., true),
            "nozzle_temperature" => (150., 320., true),
            "filament_flow_ratio" => (0.8, 1.2, false),
            "filament_max_volumetric_speed" => (1., 60., false),
            _ => bail!("不支持此预设字段。"),
        };
        let n = value.as_f64().context("预设值必须为数值。")?;
        ensure!(
            (min..=max).contains(&n) && (!integer || n.fract() == 0.),
            "参数 {key} 范围或精度错误。"
        );
    }
    Ok(())
}

// xmltree::Element::parse discards attribute prefixes. Keep p:path, p:UUID and
// xml:lang by using xml-rs events to populate the same tree we serialize.
pub(crate) fn xml(z: &mut Package, path: &str) -> Result<Element> {
    let data = small(z, path)?;
    ensure!(
        !std::str::from_utf8(&data)?.contains("<!DOCTYPE"),
        "不支持含 DTD 的 3MF。"
    );
    let mut stack = vec![Element::new("document")];
    for event in EventReader::new(data.as_slice()) {
        match event? {
            XmlEvent::StartElement {
                name,
                attributes,
                namespace,
            } => {
                ensure!(stack.len() < 64, "工程 XML 层级过多。");
                let mut elem = Element::new(&name.local_name);
                elem.prefix = name.prefix;
                elem.namespace = name.namespace;
                elem.namespaces = Some(namespace);
                for a in attributes {
                    let qualified = match a.name.prefix {
                        Some(prefix) => format!("{prefix}:{}", a.name.local_name),
                        None => a.name.local_name,
                    };
                    elem.attributes.insert(qualified, a.value);
                }
                stack.push(elem);
            }
            XmlEvent::EndElement { .. } => {
                let element = stack.pop().context("工程 XML 不完整。")?;
                stack
                    .last_mut()
                    .context("工程 XML 缺少父节点。")?
                    .children
                    .push(XMLNode::Element(element));
            }
            XmlEvent::Characters(s) | XmlEvent::CData(s) => {
                stack
                    .last_mut()
                    .context("工程 XML 缺少根节点。")?
                    .children
                    .push(XMLNode::Text(s));
            }
            _ => {}
        }
    }
    match stack[0].children.pop() {
        Some(XMLNode::Element(root)) => Ok(root),
        _ => bail!("工程 XML 缺少根节点。"),
    }
}

trait Tags {
    fn tags(&self, tag: &'static str) -> impl Iterator<Item = &Element>;
    fn attr(&self, key: &str) -> Result<&str>;
    fn meta(&self, key: &str) -> Option<&str>;
}

impl Tags for Element {
    fn tags(&self, tag: &'static str) -> impl Iterator<Item = &Element> {
        self.children
            .iter()
            .filter_map(XMLNode::as_element)
            .filter(move |e| e.name == tag)
    }

    fn attr(&self, key: &str) -> Result<&str> {
        self.attributes
            .get(key)
            .map(String::as_str)
            .with_context(|| format!("工程缺少属性 {key}"))
    }

    fn meta(&self, key: &str) -> Option<&str> {
        self.tags("metadata")
            .find(|m| m.attributes.get("key").is_some_and(|v| v == key))?
            .attributes
            .get("value")
            .map(String::as_str)
    }
}

fn config(z: &mut Package) -> Result<Value> {
    let cfg: Value =
        serde_json::from_slice(&small(z, CONFIG)?).context("工程配置不是有效的 JSON。")?;
    ensure!(cfg.is_object(), "工程配置应为 JSON 对象。");
    let scripts = &cfg["post_process"];
    ensure!(
        scripts.is_null() || scripts == "" || scripts.as_array().is_some_and(Vec::is_empty),
        "不接收含后处理脚本的工程，请先在 Studio 清除脚本。"
    );
    Ok(cfg)
}

fn numeric(value: &Value) -> Result<f64> {
    let x = match value {
        Value::String(s) => s.trim_end_matches('%').parse()?,
        _ => value.as_f64().context("工程含无效的工艺数值。")?,
    };
    ensure!(x.is_finite(), "工程含无效的工艺数值。");
    Ok(x)
}

fn settings(cfg: &Value) -> Result<Value> {
    let mut result = json!({});
    for key in PROCESS.into_iter().chain(FILAMENT) {
        let value = if cfg[key].is_array() {
            &cfg[key][0]
        } else {
            &cfg[key]
        };
        result[key] = if value.is_null() || value == "nil" {
            Value::Null
        } else {
            let n = numeric(value)?;
            if n.fract() == 0.0 {
                json!(n as i64)
            } else {
                json!(n)
            }
        };
    }
    Ok(result)
}

fn part_list(obj: &Element) -> Result<Vec<Value>> {
    let volumes: Vec<_> = obj.tags("part").collect();
    if volumes.len() < 2
        || volumes
            .iter()
            .any(|p| p.attr("subtype").ok() != Some("normal_part"))
    {
        return Ok(Vec::new());
    }
    let oid = obj.attr("id")?;
    volumes
        .iter()
        .map(|p| {
            let id = p.attr("id")?;
            let name = p
                .meta("name")
                .map(str::to_owned)
                .unwrap_or_else(|| format!("部件 {id}"));
            Ok(json!({"id":format!("{oid}:{id}"),"name":name}))
        })
        .collect()
}

// Legacy U1 jobs did not store the bed in the job row. Read their archived
// U1 profile without rewriting history or decompressing the full G-code.
pub fn archived_u1_bed(path: &Path) -> Result<Value> {
    let cfg = config(&mut open(path)?)?;
    ensure!(
        cfg["printer_model"] == "Snapmaker U1",
        "机型与历史记录不一致"
    );
    let mut snapshot = json!({"bed_type":cfg["curr_bed_type"],
        "first_layer_height":numeric(&cfg["initial_layer_print_height"])?});
    if cfg["curr_bed_type"] == "Textured PEI Plate"
        && let Some(temps) = cfg["textured_plate_temp_initial_layer"].as_array()
        && let Some(temp) = temps.first()
        && temps.iter().all(|t| t == temp)
    {
        snapshot["first_layer_bed_temp"] = json!(numeric(temp)?);
    }
    Ok(snapshot)
}

pub fn inspect(path: &Path) -> Result<Value> {
    let mut z = open(path)?;
    let mut info = json!({
        "machine":"", "nozzle":"", "material":"", "settings":settings(&Value::Null)?,
        "plates":[], "editable":false, "warning":"缺少可编辑的工程信息，请提供带模型与切片配置的 3MF。"
    });
    if z.index_for_name(CONFIG).is_none() {
        return Ok(info);
    }
    let cfg = config(&mut z)?;
    if z.index_for_name(OBJECTS).is_none() {
        return Ok(info);
    }
    if let (Some(machine), Some(nozzles), Some(material)) = (
        cfg["printer_model"].as_str(),
        cfg["nozzle_diameter"].as_array(),
        cfg["filament_type"][0].as_str(),
    ) {
        let diameters = nozzles.iter().map(numeric).collect::<Result<Vec<_>>>()?;
        info["machine"] = json!(machine);
        if machine == "Snapmaker U1" || machine == kx::MODEL {
            info["bed_type"] = cfg["curr_bed_type"].clone();
        }
        info["nozzle"] = json!(
            diameters
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" / ")
        );
        info["material"] = json!(material);
        info["settings"] = settings(&cfg)?;
    }
    let root = xml(&mut z, OBJECTS)?;
    let mut objects = HashMap::new();
    for obj in root.tags("object") {
        let id = obj.attr("id")?;
        let name = obj
            .meta("name")
            .map(str::to_owned)
            .unwrap_or_else(|| format!("对象 {id}"));
        ensure!(
            objects.insert(id, (name, part_list(obj)?)).is_none(),
            "工程内存在重复的对象编号。"
        );
    }
    let mut plates = Vec::new();
    let mut has_items = false;
    for plate in root.tags("plate") {
        let number = plates.len() + 1;
        ensure!(
            plate
                .meta("plater_id")
                .context("缺少盘号。")?
                .parse::<usize>()?
                == number,
            "盘号不连续，请在 Studio 重新保存工程。"
        );
        let mut ids = Vec::new();
        let mut counts = HashMap::new();
        for instance in plate.tags("model_instance") {
            let id = instance.meta("object_id").context("缺少盘内对象编号。")?;
            let count = counts.entry(id).or_insert(0usize);
            if *count == 0 {
                ids.push(id);
            }
            *count += 1;
        }
        let mut items = Vec::new();
        for id in ids {
            let (name, parts) = objects.get(id).context("无法定位盘内对象。")?;
            items.push(json!({"id":id,"name":name,"count":counts[id],"parts":parts}));
        }
        has_items |= !items.is_empty();
        plates.push(
            json!({"number":number, "name":plate.meta("plater_name").unwrap_or_default(),
            "thumbnail": z.index_for_name(&format!("Metadata/plate_{number}.png")).is_some(),
            "objects":items}),
        );
    }
    info["plates"] = json!(plates);
    if info["machine"] != ""
        && info["material"] != ""
        && info["nozzle"] != ""
        && has_items
        && z.by_name(MODEL)?.size() <= MAX_METADATA
    {
        info["editable"] = json!(true);
        let overrides = z.file_names().any(|n| {
            n.starts_with("Metadata/")
                && n != "Metadata/cut_information.xml"
                && (n.ends_with(".txt") || n.ends_with(".xml"))
        });
        info["warning"] = json!(if overrides {
            "工程含局部设置，请核对分层和支撑。"
        } else {
            ""
        });
    } else if z.file_names().any(|n| n.ends_with(".gcode")) {
        info["warning"] = json!("缺少可编辑模型，请上传完整工程后切片。");
    }
    Ok(info)
}

fn studio_run(work: &Path, studio: &Path, picks: &[Pick], slice: bool) -> Result<Value> {
    let mut cmd = Command::new(studio);
    cmd.current_dir(work)
        .env("TEMP", work)
        .env("TMP", work)
        .args([
            "--debug",
            "1",
            "--arrange",
            if picks.is_empty() { "0" } else { "1" },
            "--outputdir",
        ])
        .arg(work);
    if picks.iter().any(|p| p.id.contains(':')) {
        cmd.arg("--ensure-on-bed");
    }
    if slice {
        cmd.args(["--slice", "1"]);
    }
    cmd.args(["--export-3mf", "result.3mf"])
        .arg(work.join("input.3mf"));
    run_studio(work, cmd)
}

fn run_studio(work: &Path, mut cmd: Command) -> Result<Value> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn().context("无法启动 Bambu Studio。")?;
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() > Duration::from_secs(600) {
            child.kill()?;
            child.wait()?;
            bail!("Studio 处理超过十分钟，已终止本次任务。");
        }
        thread::sleep(Duration::from_millis(100));
    };
    let report: Value = serde_json::from_slice(
        &fs::read(work.join("result.json")).context("Studio 未生成处理报告，请核对工程。")?,
    )?;
    if report["return_code"] == -21 {
        bail!("自动排盘失败，请减少零件数量后重试。");
    }
    ensure!(
        status.success() && report["return_code"] == 0 && work.join("result.3mf").is_file(),
        "Studio 处理失败（{}）{}",
        report["return_code"],
        report["error_string"]
    );
    Ok(report)
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Filament {
    pub id: usize,
    pub material: String,
    pub color: String,
}

fn materials(plate: &Element) -> Result<Vec<Filament>> {
    let mut used = HashSet::new();
    let mut tools = Vec::new();
    for filament in plate.tags("filament") {
        let id = filament.attr("id")?.parse::<usize>()?;
        let material = filament.attr("type")?;
        let color = filament.attr("color")?;
        ensure!(
            (1..=64).contains(&id)
                && used.insert(id)
                && !material.is_empty()
                && color.starts_with('#')
                && matches!(color.len(), 7 | 9)
                && color[1..].bytes().all(|b| b.is_ascii_hexdigit()),
            "切片的耗材编号、材料或颜色无效"
        );
        tools.push(Filament {
            id,
            material: material.into(),
            color: color[..7].to_ascii_uppercase(),
        });
    }
    ensure!(!tools.is_empty(), "切片未列出使用的耗材");
    Ok(tools)
}

// Mapping indices are project filament IDs, even for a plate using only #1 and #3.
pub fn mapping(path: &Path) -> Result<(Vec<Filament>, usize)> {
    let mut z = open(path)?;
    let root = xml(&mut z, "Metadata/slice_info.config")?;
    let plate = root.get_child("plate").context("切片缺少盘信息")?;
    ensure!(
        root.tags("plate").count() == 1
            && plate.meta("index") == Some("1")
            && plate.meta("outside") == Some("false")
            && plate
                .tags("object")
                .all(|o| o.attr("skipped").ok() == Some("false"))
            && plate.tags("nozzle").count() <= 1,
        "需要重新切片为单喷嘴、单盘任务"
    );
    plate_mapping(plate, &config(&mut z)?)
}

fn plate_mapping(plate: &Element, config: &Value) -> Result<(Vec<Filament>, usize)> {
    let tools = materials(plate)?;
    let all = config["filament_type"].as_array().context("没有耗材配置")?;
    ensure!(
        all.len() <= 64
            && tools
                .iter()
                .all(|t| all.get(t.id - 1).and_then(Value::as_str) == Some(&t.material)),
        "切片耗材与工程配置不一致"
    );
    Ok((tools, all.len()))
}

pub fn stored_plates(path: &Path) -> Result<Vec<crate::storage::Plate>> {
    let mut z = open(path)?;
    let root = xml(&mut z, "Metadata/slice_info.config")?;
    let cfg = config(&mut z)?;
    let machine = cfg["printer_model"]
        .as_str()
        .filter(|m| !m.is_empty())
        .context("机内文件缺少机型")?;
    let diameters = cfg["nozzle_diameter"]
        .as_array()
        .filter(|a| !a.is_empty())
        .context("切片缺少喷嘴规格")?
        .iter()
        .map(numeric)
        .collect::<Result<Vec<_>>>()?;
    let nozzle = diameters
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" / ");
    let mut numbers = HashSet::new();
    let mut plates = Vec::new();
    for p in root.tags("plate") {
        let number = p.meta("index").context("切片缺少盘号")?.parse::<usize>()?;
        ensure!(
            number > 0 && numbers.insert(number),
            "机内切片盘号无效或重复"
        );
        let entry = format!("Metadata/plate_{number}.gcode");
        if z.index_for_name(&entry).is_none() {
            continue;
        }
        let size = z.by_name(&entry)?.size();
        let (tools, count) = plate_mapping(p, &cfg)?;
        let reason = if !(1..=512 * 1024 * 1024).contains(&size) {
            Some("本盘切片为空或超过 512 MiB")
        } else if p.meta("outside") != Some("false")
            || p.tags("object").next().is_none()
            || !p
                .tags("object")
                .all(|o| o.attr("skipped").ok() == Some("false"))
        {
            Some("本盘有越界、跳过或未确认的对象，请在 Studio 检查")
        } else if diameters.len() != 1
            || p.tags("nozzle").count() > 1
            || p.meta("nozzle_diameters")
                .is_some_and(|n| n.parse::<f64>().ok() != Some(diameters[0]))
        {
            Some("多喷嘴或喷嘴规格不一致，请在 Studio 确认映射")
        } else {
            None
        };
        plates.push(crate::storage::Plate {
            number,
            machine: machine.to_owned(),
            nozzle: nozzle.clone(),
            bed_type: cfg["curr_bed_type"].as_str().map(str::to_owned),
            tools,
            count,
            layers: None,
            reason: reason.map(str::to_owned),
        });
    }
    ensure!(!plates.is_empty(), "机内工程中未找到已切片的打印盘");
    plates.sort_by_key(|p| p.number);
    Ok(plates)
}

fn slice_stats(output: &Path, expected: usize, info: &Value, report: &Value) -> Result<Value> {
    let mut z = open(output)?;
    ensure!(
        z.by_name("Metadata/plate_1.gcode")?.size() > 0,
        "切片缺少有效的打印数据。"
    );
    let root = xml(&mut z, "Metadata/slice_info.config")?;
    let p = root.get_child("plate").context("缺少切片盘信息。")?;
    ensure!(
        p.meta("index") == Some("1")
            && p.meta("outside") == Some("false")
            && p.tags("object").count() == expected
            && p.tags("object")
                .all(|o| o.attr("skipped").ok() == Some("false")),
        "切片有越界、跳过或数量不符的对象，请在 Studio 检查。"
    );
    let tools = materials(p)?;
    let material = tools
        .iter()
        .map(|t| t.material.as_str())
        .collect::<Vec<_>>()
        .join(" / ");
    let report_plate = report["sliced_plates"]
        .as_array()
        .filter(|a| a.len() == 1 && a[0].is_object())
        .context("Studio 缺少单盘切片报告。")?;
    let warning = match report_plate[0].get("warning_message") {
        None => None,
        Some(value) => Some(
            value
                .as_str()
                .context("无法识别 Studio 警告，请在 Studio 中核对。")?,
        )
        .filter(|text| !text.is_empty()),
    };
    let printable = p.tags("nozzle").count() <= 1
        && !info["nozzle"]
            .as_str()
            .context("缺少机型喷嘴。")?
            .contains(" / ")
        && warning.is_none();
    let warning = match warning {
        Some(text) => text,
        None if printable => info["warning"].as_str().context("缺少工程检查结果。")?,
        None => "当前拓竹多喷嘴任务需要单独的喷头映射，暂不能直发。",
    };
    Ok(
        json!({"seconds":p.meta("prediction").context("缺少预计用时。")?.parse::<u64>()?,
              "grams":p.meta("weight").context("缺少预计用量。")?.parse::<f64>()?,
              "printable":printable, "warning":warning, "print_material":material,"tools":tools}),
    )
}

pub fn build(
    source: &Path,
    work: &Path,
    studio: &Path,
    plate: usize,
    selections: &[Pick],
    changes: &Value,
    slice: bool,
) -> Result<(Value, Value)> {
    ensure!(plate > 0, "无效的盘号。");
    let work = std::path::absolute(work)?;
    let output = work.join("result.3mf");
    ensure!(
        !output.exists() && !work.join("result.json").exists(),
        "请使用独立工作目录。"
    );
    let mut src = open(source)?;
    let mut cfg = config(&mut src)?;
    edit::apply_settings(&mut cfg, changes)?;
    let expected = edit::prepare(
        &mut src,
        &work.join("input.3mf"),
        plate,
        selections,
        &mut cfg,
    )?;
    ensure!(
        selections.is_empty() || expected == selections.iter().map(|p| p.copies).sum::<usize>(),
        "新盘中的零件数量与所选数量不一致。"
    );
    let report = studio_run(&work, studio, selections, slice)?;
    let info = inspect(&output)?;
    let plates = info["plates"].as_array().context("缺少输出盘。")?;
    ensure!(
        plates.len() == 1
            && plates[0]["objects"]
                .as_array()
                .context("缺少输出对象。")?
                .iter()
                .filter_map(|o| o["count"].as_u64())
                .sum::<u64>()
                == expected as u64,
        "未能将指定数量完整排在同一盘，请减少份数。"
    );
    for (key, value) in changes.as_object().context("参数应为 JSON 对象。")? {
        ensure!(
            info["settings"][key].as_f64() == value.as_f64(),
            "Studio 输出参数与预设不符，请检查目标工程。"
        );
    }
    let stats = if slice {
        slice_stats(&output, expected, &info, &report)?
    } else {
        json!({})
    };
    Ok((info, stats))
}
