use super::*;
use std::{
    collections::BTreeSet,
    io::{self, BufWriter, Write},
};
use uuid::Uuid;
use zip::{ZipWriter, write::SimpleFileOptions};

type Writer = ZipWriter<BufWriter<File>>;
const PRODUCTION: &str = "http://schemas.microsoft.com/3dmanufacturing/production/2015/06";

pub(super) fn apply_settings(cfg: &mut Value, changes: &Value) -> Result<()> {
    let fields = changes.as_object().context("预设必须为 JSON 对象。")?;
    if fields.is_empty() {
        return Ok(());
    }
    validate_settings(changes)?;
    for (key, value) in fields {
        ensure!(!cfg[key].is_null(), "目标工程缺少参数 {key}。");
        let n = numeric(value)?;
        let text = if key == "sparse_infill_density" {
            format!("{n}%")
        } else {
            n.to_string()
        };
        let filament = FILAMENT.contains(&key.as_str());
        if filament {
            if key == "nozzle_temperature" {
                let low = &cfg["nozzle_temperature_range_low"][0];
                let high = &cfg["nozzle_temperature_range_high"][0];
                ensure!(
                    (low.is_null() || n >= numeric(low)?)
                        && (high.is_null() || n <= numeric(high)?),
                    "温度超出目标工程中第一种耗材的标注范围。"
                );
            }
            // Each spool can have several contiguous nozzle/extruder variants.
            let count = cfg["filament_type"]
                .as_array()
                .context("缺少耗材列表。")?
                .len();
            let slots = cfg[key].as_array_mut().context("缺少耗材参数。")?;
            ensure!(
                count > 0 && !slots.is_empty() && slots.len() % count == 0,
                "无法识别目标工程的耗材槽位。"
            );
            let variants = slots.len() / count;
            slots[..variants].fill(json!(text));
        } else {
            cfg[key] = json!(text);
        }
        if let Some(diff) = cfg
            .get_mut("different_settings_to_system")
            .and_then(Value::as_array_mut)
            .filter(|v| !v.is_empty())
        {
            let slot = diff
                .get_mut(usize::from(filament))
                .context("缺少预设变更记录。")?;
            let mut names: BTreeSet<_> = slot
                .as_str()
                .context("无法识别预设变更记录。")?
                .split(';')
                .filter(|v| !v.is_empty())
                .collect();
            names.insert(key);
            *slot = json!(names.into_iter().collect::<Vec<_>>().join(";"));
        }
    }
    Ok(())
}

fn take(elem: &mut Element, tag: &str) -> Vec<Element> {
    elem.children
        .extract_if(.., |node| node.as_element().is_some_and(|e| e.name == tag))
        .filter_map(|node| match node {
            XMLNode::Element(e) => Some(e),
            _ => None,
        })
        .collect()
}

fn keep(elem: &mut Element, tag: &str, accept: impl Fn(&Element) -> bool) {
    elem.children
        .retain(|node| node.as_element().is_none_or(|e| e.name != tag || accept(e)));
}

fn set_meta(elem: &mut Element, key: &str, value: String) {
    let tags = elem.children.iter_mut().filter_map(XMLNode::as_mut_element);
    if let Some(m) = tags
        .into_iter()
        .find(|e| e.name == "metadata" && e.attr("key").ok() == Some(key))
    {
        m.attributes.insert("value".into(), value);
    } else {
        let mut tag = Element::new("metadata");
        tag.attributes.insert("key".into(), key.into());
        tag.attributes.insert("value".into(), value);
        elem.children.insert(0, XMLNode::Element(tag));
    }
}

fn find_object(root: &Element, id: &str) -> Result<Element> {
    root.tags("object")
        .find(|e| e.attr("id").ok() == Some(id))
        .cloned()
        .context("无法定位对象。")
}

// Each selected component needs its own top-level object for the slicer to
// arrange it independently. Leave the mesh and its relative transform intact.
fn separate(
    settings: &mut Element,
    resources: &mut Element,
    oid: &str,
    pid: &str,
    target: &str,
) -> Result<()> {
    let mut object = find_object(settings, oid)?;
    ensure!(
        !part_list(&object)?.is_empty(),
        "含修改器或负体积的组合不能单独拆分。"
    );
    keep(&mut object, "part", |e| e.attr("id").ok() == Some(pid));
    ensure!(object.tags("part").count() == 1, "无法识别所选部件。");
    let part = object.get_child("part").context("缺少所选部件。")?;
    let name = part
        .meta("name")
        .map(str::to_owned)
        .unwrap_or_else(|| format!("部件 {pid}"));
    let extruder = part
        .meta("extruder")
        .filter(|s| *s != "0")
        .map(str::to_owned);
    let faces = part
        .get_child("mesh_stat")
        .and_then(|e| e.attributes.get("face_count"))
        .cloned();
    object.attributes.insert("id".into(), target.into());
    set_meta(&mut object, "name", name);
    if let Some(slot) = extruder {
        set_meta(&mut object, "extruder", slot);
    }
    keep(&mut object, "metadata", |m| {
        !m.attributes.contains_key("face_count")
    });
    if let Some(count) = faces {
        let mut tag = Element::new("metadata");
        tag.attributes.insert("face_count".into(), count);
        object.children.insert(0, XMLNode::Element(tag));
    }
    let mut resource = find_object(resources, oid)?;
    resource.attributes.insert("id".into(), target.into());
    let attr = format!("{}:UUID", production_prefix(&resource)?);
    resource.attributes.insert(attr, Uuid::new_v4().to_string());
    let group = resource
        .get_mut_child("components")
        .context("对象没有独立组件。")?;
    keep(group, "component", |e| e.attr("objectid").ok() == Some(pid));
    ensure!(
        group.tags("component").count() == 1,
        "此部件没有独立的几何引用，请在 Studio 拆分。"
    );
    resources.children.push(XMLNode::Element(resource));
    settings.children.push(XMLNode::Element(object));
    Ok(())
}

// Studio uses a square grid with a 20% gap between plates.
fn plate_origin(cfg: &Value, number: usize, total: usize) -> Result<(f64, f64)> {
    let points = cfg["printable_area"]
        .as_array()
        .context("缺少可打印区域。")?;
    let mut min = [f64::INFINITY; 2];
    let mut max = [f64::NEG_INFINITY; 2];
    for point in points {
        let (x, y) = point
            .as_str()
            .and_then(|p| p.split_once('x'))
            .context("可打印区域无效。")?;
        for (i, c) in [x, y].iter().enumerate() {
            let d = c.parse::<f64>()?;
            ensure!(d.is_finite(), "可打印区域无效。");
            min[i] = min[i].min(d);
            max[i] = max[i].max(d);
        }
    }
    ensure!(max[0] > min[0] && max[1] > min[1], "可打印区域无效。");
    let cols = (total as f64).sqrt().ceil() as usize;
    Ok((
        ((number - 1) % cols) as f64 * (max[0] - min[0]) * 1.2,
        -(((number - 1) / cols) as f64) * (max[1] - min[1]) * 1.2,
    ))
}

fn production_prefix(e: &Element) -> Result<&str> {
    e.namespaces
        .as_ref()
        .and_then(|ns| ns.iter().find(|(_, uri)| *uri == PRODUCTION))
        .map(|(prefix, _)| prefix)
        .context("模型缺少 3MF 组件命名空间。")
}

// Studio creates model objects when the first build item for each ID appears.
// A mixed plate of whole objects and separated parts may reorder those items.
fn ordinals(build: &Element) -> Result<HashMap<String, String>> {
    let mut order = HashMap::new();
    for item in build.tags("item") {
        let n = order.len() + 1;
        order
            .entry(item.attr("objectid")?.to_owned())
            .or_insert_with(|| n.to_string());
    }
    Ok(order)
}

fn populate(
    plate: &mut Element,
    build: &mut Element,
    origin: (f64, f64),
    mut requested: HashMap<&str, Vec<(String, usize)>>,
) -> Result<()> {
    let whole = requested.is_empty();
    let mut identify = 1000;
    let mut items = HashMap::<String, Vec<Element>>::new();
    for item in take(build, "item") {
        items
            .entry(item.attr("objectid")?.to_owned())
            .or_default()
            .push(item);
    }
    let mut counts = HashMap::<String, usize>::new();
    for instance in take(plate, "model_instance") {
        let id = instance.meta("object_id").context("缺少对象编号。")?;
        // Copy a selected object from its first instance on this plate. The
        // requested number is the final quantity, independent of existing copies.
        let targets = if whole {
            vec![(id.to_owned(), 1)]
        } else if let Some(targets) = requested.remove(id) {
            targets
        } else {
            continue;
        };
        let idx = instance
            .meta("instance_id")
            .context("缺少实例编号。")?
            .parse::<usize>()?;
        let item = items
            .get(id)
            .and_then(|row| row.get(idx))
            .context("无法定位所选实例。")?;
        ensure!(
            matches!(
                item.attributes.get("printable").map(String::as_str),
                None | Some("1" | "true")
            ),
            "所选内容含不可打印对象，请在 Studio 检查。"
        );
        // The 3MF standard defines identity when the optional transform is absent.
        let mut t: Vec<_> = item
            .attributes
            .get("transform")
            .map(String::as_str)
            .unwrap_or("1 0 0 0 1 0 0 0 1 0 0 0")
            .split_whitespace()
            .map(str::parse::<f64>)
            .collect::<std::result::Result<_, _>>()?;
        ensure!(
            t.len() == 12 && t.iter().all(|v| v.is_finite()),
            "对象变换矩阵不完整。"
        );
        t[9] -= origin.0;
        t[10] -= origin.1;
        let transform = t
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" ");
        for (target, copies) in targets {
            let count = counts.entry(target.clone()).or_default();
            for _ in 0..copies {
                let mut item = item.clone();
                let mut inst = instance.clone();
                item.attributes
                    .insert("transform".into(), transform.clone());
                if !whole {
                    let attr = format!("{}:UUID", production_prefix(&item)?);
                    item.attributes.insert(attr, Uuid::new_v4().to_string());
                    item.attributes.insert("objectid".into(), target.clone());
                    set_meta(&mut inst, "object_id", target.clone());
                    set_meta(&mut inst, "identify_id", identify.to_string());
                    identify += 1;
                }
                set_meta(&mut inst, "instance_id", count.to_string());
                *count += 1;
                plate.children.push(XMLNode::Element(inst));
                build.children.push(XMLNode::Element(item));
            }
        }
    }
    ensure!(requested.is_empty(), "所选对象不在该盘。");
    ensure!(!counts.is_empty(), "该盘没有所选对象。");
    Ok(())
}

fn entry(dst: &mut Writer, name: &str) -> Result<()> {
    dst.start_file(
        name,
        SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(2)),
    )?;
    Ok(())
}

// Studio's layer and brim attachments refer to one-based model ordinals, not resource IDs.
fn sidecars(
    src: &mut Package,
    dst: &mut Writer,
    indices: &HashMap<String, Vec<String>>,
) -> Result<()> {
    for name in [
        "Metadata/layer_config_ranges.xml",
        "Metadata/cut_information.xml",
    ] {
        if src.index_for_name(name).is_none() {
            continue;
        }
        let mut root = xml(src, name)?;
        for item in take(&mut root, "object") {
            if let Some(targets) = indices.get(item.attr("id")?) {
                for n in targets {
                    let mut item = item.clone();
                    item.attributes.insert("id".into(), n.clone());
                    root.children.push(XMLNode::Element(item));
                }
            }
        }
        entry(dst, name)?;
        root.write(&mut *dst)?;
    }
    for name in [
        "Metadata/layer_heights_profile.txt",
        "Metadata/brim_ear_points.txt",
    ] {
        if src.index_for_name(name).is_none() {
            continue;
        }
        let mut out = String::new();
        for row in std::str::from_utf8(&small(src, name)?)?.split_inclusive('\n') {
            if let Some(item) = row.strip_prefix("object_id=") {
                let (old, data) = item.split_once('|').context("局部配置格式无效。")?;
                if let Some(targets) = indices.get(old) {
                    for (i, n) in targets.iter().enumerate() {
                        if i > 0 && !data.ends_with('\n') {
                            out.push('\n')
                        }
                        out.push_str(&format!("object_id={n}|{data}"));
                    }
                }
            } else {
                out.push_str(row);
            }
        }
        if !out.is_empty() {
            entry(dst, name)?;
            dst.write_all(out.as_bytes())?;
        }
    }
    Ok(())
}

pub(super) fn prepare(
    src: &mut Package,
    destination: &Path,
    number: usize,
    selections: &[Pick],
    cfg: &mut Value,
) -> Result<usize> {
    super::validate_picks(selections)?;
    ensure!(number > 0, "盘号必须大于零。");
    let mut settings = xml(src, OBJECTS)?;
    let mut model = xml(src, MODEL)?;
    let plates = take(&mut settings, "plate");
    let total = plates.len();
    let mut plate = plates.into_iter().nth(number - 1).context("盘号不存在。")?;
    ensure!(
        plate
            .meta("plater_id")
            .context("缺少盘号。")?
            .parse::<usize>()?
            == number,
        "盘号不连续。"
    );
    keep(&mut settings, "assemble", |_| false);
    keep(&mut plate, "metadata", |m| {
        !m.attr("key")
            .is_ok_and(|key| key.ends_with("_file") || key == "gcode_file_md5")
    });
    set_meta(&mut plate, "plater_id", "1".into());
    set_meta(&mut plate, "locked", "false".into());
    let mut original = ordinals(model.get_child("build").context("模型缺少构建项。")?)?;
    let resources = model.get_mut_child("resources").context("模型缺少资源。")?;
    // Material and texture resources share the model's numeric ID space.
    let mut max_id = 0u32;
    for resource in resources.children.iter().filter_map(XMLNode::as_element) {
        if let Some(id) = resource.attributes.get("id") {
            max_id = max_id.max(id.parse()?);
        }
    }
    for obj in resources.tags("object") {
        for component in obj.tags("components").flat_map(|g| g.tags("component")) {
            max_id = max_id.max(component.attr("objectid")?.parse()?);
        }
    }
    let mut requested = HashMap::<&str, Vec<(String, usize)>>::new();
    for pick in selections {
        if let Some((oid, pid)) = pick.id.split_once(':') {
            max_id = max_id.checked_add(1).context("模型编号溢出。")?;
            let target = max_id.to_string();
            separate(&mut settings, resources, oid, pid, &target)?;
            original.insert(
                target.clone(),
                original.get(oid).context("缺少原始对象。")?.clone(),
            );
            requested
                .entry(oid)
                .or_default()
                .push((target, pick.copies));
        } else {
            requested
                .entry(&pick.id)
                .or_default()
                .push((pick.id.clone(), pick.copies));
        }
    }
    let build = model.get_mut_child("build").context("模型缺少构建项。")?;
    populate(
        &mut plate,
        build,
        plate_origin(cfg, number, total)?,
        requested,
    )?;
    let keep_ids = ordinals(build)?;
    let expected = plate.tags("model_instance").count();
    settings.children.push(XMLNode::Element(plate));
    let retained = |e: &Element| e.attr("id").is_ok_and(|id| keep_ids.contains_key(id));
    keep(&mut settings, "object", retained);
    let mut paths = BTreeSet::new();
    let mut indices = HashMap::<String, Vec<String>>::new();
    let resources = model.get_mut_child("resources").context("模型缺少资源。")?;
    keep(resources, "object", retained);
    ensure!(
        resources.tags("object").count() == keep_ids.len(),
        "盘内有无法定位的模型。"
    );
    for obj in resources.tags("object") {
        let old = original
            .get(obj.attr("id")?)
            .context("无法定位原始对象。")?;
        indices
            .entry(old.clone())
            .or_default()
            .push(keep_ids[obj.attr("id")?].clone());
        for component in obj.tags("components").flat_map(|g| g.tags("component")) {
            let path = component
                .attr(&format!("{}:path", production_prefix(component)?))?
                .trim_start_matches('/');
            ensure!(
                path.strip_prefix("3D/Objects/")
                    .is_some_and(|s| !s.contains('/') && s.ends_with(".model")),
                "不支持此组件引用方式，请用 Studio 另存为新工程。"
            );
            paths.insert(path.to_owned());
        }
    }
    for key in ["wipe_tower_x", "wipe_tower_y"] {
        if let Some(values) = cfg[key].as_array().filter(|a| a.len() > 1) {
            cfg[key] = json!([values.get(number - 1).context("缺少擦拭塔位置。")?]);
        }
    }
    let mut dst = ZipWriter::new(BufWriter::new(File::create_new(destination)?));
    sidecars(src, &mut dst, &indices)?;
    entry(&mut dst, TYPES)?;
    dst.write_all(&small(src, TYPES)?)?;
    for rel in ["_rels/.rels", "3D/_rels/3dmodel.model.rels"] {
        let root = rel == "_rels/.rels";
        if !root && paths.is_empty() {
            continue;
        }
        let mut links = xml(src, rel)?;
        keep(&mut links, "Relationship", |e| {
            e.attr("Target").is_ok_and(|path| {
                let path = path.trim_start_matches('/');
                if root {
                    path == MODEL
                } else {
                    paths.contains(path)
                }
            })
        });
        entry(&mut dst, rel)?;
        links.write(&mut dst)?;
    }
    for path in paths {
        let file = src.by_name(&path)?;
        let size = file.size();
        entry(&mut dst, &path)?;
        ensure!(
            io::copy(&mut file.take(size + 1), &mut dst)? == size,
            "模型条目大小异常。"
        );
    }
    entry(&mut dst, MODEL)?;
    model.write(&mut dst)?;
    entry(&mut dst, OBJECTS)?;
    settings.write(&mut dst)?;
    entry(&mut dst, CONFIG)?;
    serde_json::to_writer(&mut dst, cfg)?;
    dst.finish()?.flush()?;
    Ok(expected)
}
