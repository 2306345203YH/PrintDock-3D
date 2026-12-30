//! Snapmaker Orca cannot export a project headlessly in 2.4.1. Its binary
//! STL export includes every instance, in build order, after transforms.
//! Recover only a verified rotation about Z and a translation per copy.
use super::*;

pub(super) fn labels(settings: &Element) -> Option<Element> {
    let mut labelled = settings.clone();
    let plate = settings.get_child("plate")?;
    let mut total = 0usize;
    for obj in labelled
        .children
        .iter_mut()
        .filter_map(XMLNode::as_mut_element)
        .filter(|e| e.name == "object")
    {
        let id = obj.attr("id").ok()?.parse::<u32>().ok()?.to_string();
        let copies = plate
            .tags("model_instance")
            .filter(|m| m.meta("object_id") == Some(&id))
            .count();
        for part in obj.tags("part") {
            let faces = part
                .get_child("mesh_stat")?
                .attr("face_count")
                .ok()?
                .parse::<usize>()
                .ok()?;
            total = total.checked_add(faces.checked_mul(copies)?)?;
        }
        // Bound each optional export to approximately 100 MB.
        if total > 2_000_000 {
            return None;
        }
        // Orca builds output filenames from object names. Only give it numeric IDs.
        obj.children.retain(|e| {
            !e.as_element()
                .is_some_and(|m| m.name == "metadata" && m.attr("key").ok() == Some("name"))
        });
        let mut name = Element::new("metadata");
        name.attributes.insert("key".into(), "name".into());
        name.attributes.insert("value".into(), format!("pd{id}"));
        obj.children.insert(0, XMLNode::Element(name));
    }
    (total > 0).then_some(labelled)
}

type Point = [f64; 3];
type Mesh = BufReader<File>;

fn mesh(path: &Path) -> Result<(Mesh, u32)> {
    let mut file = File::open(path)?;
    let mut header = [0; 84];
    file.read_exact(&mut header)?;
    let n = u32::from_le_bytes(header[80..84].try_into()?);
    ensure!(
        (1..=2_000_000).contains(&n) && file.metadata()?.len() == 84 + 50 * u64::from(n),
        "U1 STL 长度不符"
    );
    Ok((BufReader::new(file), n))
}

fn vertices(
    before: &mut Mesh,
    after: &mut Mesh,
    count: u32,
    mut f: impl FnMut(Point, Point) -> Result<()>,
) -> Result<()> {
    let mut a = [0; 50];
    let mut b = [0; 50];
    for _ in 0..count {
        before.read_exact(&mut a)?;
        after.read_exact(&mut b)?;
        for pos in [12, 24, 36] {
            let point = |data: &[u8; 50]| -> Point {
                std::array::from_fn(|i| {
                    let p = pos + 4 * i;
                    f32::from_le_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]) as f64
                })
            };
            f(point(&a), point(&b))?;
        }
    }
    Ok(())
}

fn update(item: &mut Element, before: &mut Mesh, after: &mut Mesh, count: u32) -> Result<()> {
    let offset = before.stream_position()?;
    let mut origin = None;
    let (mut dot, mut cross) = (0., 0.);
    vertices(before, after, count, |a, b| {
        let (p, q) = origin.get_or_insert((a, b));
        let (x, y, u, v) = (a[0] - p[0], a[1] - p[1], b[0] - q[0], b[1] - q[1]);
        dot += x * u + y * v;
        cross += x * v - y * u;
        Ok(())
    })?;
    let (p, q) = origin.context("空网格")?;
    let norm = dot.hypot(cross);
    ensure!(norm.is_finite() && norm > 0., "无法识别排布方向");
    let (c, s) = (dot / norm, cross / norm);
    let map = |a: Point| {
        [
            q[0] + c * (a[0] - p[0]) - s * (a[1] - p[1]),
            q[1] + s * (a[0] - p[0]) + c * (a[1] - p[1]),
            q[2] + a[2] - p[2],
        ]
    };
    before.seek(SeekFrom::Start(offset))?;
    after.seek(SeekFrom::Start(offset))?;
    vertices(before, after, count, |a, b| {
        ensure!(
            map(a).iter().zip(b).all(|(t, v)| (t - v).abs() <= 0.001),
            "排布后的顶点不匹配"
        );
        Ok(())
    })?;
    let mut t = item
        .attr("transform")?
        .split_whitespace()
        .map(str::parse::<f64>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    ensure!(t.len() == 12, "缺少有效的变换矩阵");
    for i in [0, 3, 6] {
        (t[i], t[i + 1]) = (c * t[i] - s * t[i + 1], s * t[i] + c * t[i + 1]);
    }
    let target = map([t[9], t[10], t[11]]);
    t[9..].copy_from_slice(&target);
    item.attributes.insert(
        "transform".into(),
        t.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" "),
    );
    Ok(())
}

pub(super) fn placed(work: &Path, mut model: Element) -> Result<Element> {
    let build = model.get_mut_child("build").context("缺少构建项")?;
    let mut groups = HashMap::<String, Vec<&mut Element>>::new();
    for item in build
        .children
        .iter_mut()
        .filter_map(XMLNode::as_mut_element)
        .filter(|e| e.name == "item")
    {
        groups
            .entry(item.attr("objectid")?.to_owned())
            .or_default()
            .push(item);
    }
    for file in fs::read_dir(work.join("reference"))? {
        let file = file?;
        let name = file.file_name();
        let id = name
            .to_str()
            .and_then(|n| n.strip_suffix(".stl"))
            .and_then(|n| n.rsplit_once("_pd"))
            .context("模型编号缺失")?
            .1;
        let items = groups.remove(id).context("未识别的排盘对象")?;
        let (mut before, n) = mesh(&file.path())?;
        let (mut after, m) = mesh(&work.join("arranged").join(&name))?;
        ensure!(m == n && n % items.len() as u32 == 0, "网格份数不匹配");
        let count = n / items.len() as u32;
        for item in items {
            update(item, &mut before, &mut after, count)?;
        }
    }
    ensure!(groups.is_empty(), "未取得全部排布位置");
    Ok(model)
}
