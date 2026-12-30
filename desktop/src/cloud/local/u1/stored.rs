use super::super::{PrintFile, download};
use super::*;
use crate::{
    printer::storage::Entry,
    storage::Plate,
    three_mf::{Filament, u1::BED_TYPES},
};
use std::path::PathBuf;

fn target(link: &Link, entry: &Entry) -> Result<PrintFile> {
    ensure!(link.u1, "请先连接快造 U1");
    PrintFile::parse(
        link,
        &json!({"result":{"status":{
            "print_stats":{"filename":entry.path},"virtual_sdcard":{"file_size":entry.size}
        }}}),
    )
}

fn entries(link: &Link) -> Result<Vec<Entry>> {
    ensure!(link.u1, "请先连接快造 U1");
    let files = link.get("/server/files/list?root=gcodes")?;
    let mut list = Vec::new();
    for f in files["result"].as_array().context("U1 未返回文件列表")? {
        let name = f["path"].as_str().context("U1 缺少文件名")?;
        if !name.to_ascii_lowercase().ends_with(".gcode") {
            continue;
        }
        let item = Entry {
            path: name.to_string(),
            size: f["size"].as_u64().context("U1 文件大小无效")?,
            modified: Some(f["modified"].as_f64().context("U1 文件时间无效")? as i64),
        };
        if target(link, &item).is_ok() {
            list.push(item)
        }
    }
    Ok(list)
}

pub fn list(s: &Shared, id: &str) -> Result<Vec<Entry>> {
    entries(&Link::load(s, id)?)
}

pub fn fetch(s: &Shared, id: &str, item: &Entry, dir: &Path) -> Result<PathBuf> {
    let link = Link::load(s, id)?;
    download(&link, &target(&link, item)?, dir)
}

pub fn plate(path: &Path) -> Result<Plate> {
    let slice = Slice::read(path, None)?;
    let bed = slice.bed.context("切片缺少打印板类型")?;
    ensure!(
        BED_TYPES.contains(&bed.as_str()),
        "U1 切片打印板类型无法识别"
    );
    let colors = slice.colors.context("切片缺少耗材颜色")?;
    let colors = colors.split(';').collect::<Vec<_>>();
    let mut tools = Vec::new();
    for (i, material) in slice.tools {
        let color = colors.get(i).context("切片缺少喷头颜色")?.trim();
        ensure!(
            color.starts_with('#')
                && matches!(color.len(), 7 | 9)
                && color[1..].bytes().all(|c| c.is_ascii_hexdigit()),
            "切片耗材颜色无效"
        );
        tools.push(Filament {
            id: i + 1,
            material,
            color: color[..7].to_ascii_uppercase(),
        });
    }
    let nozzle = if slice.nozzle == [slice.nozzle[0]; 4] {
        slice.nozzle[0].to_string()
    } else {
        slice.nozzle.map(|n| n.to_string()).join(" / ")
    };
    Ok(Plate {
        number: 1,
        machine: "Snapmaker U1".into(),
        nozzle,
        bed_type: Some(bed),
        layers: slice.layers,
        tools,
        count: 4,
        reason: None,
    })
}

pub fn available(s: &Shared, id: &str) -> Result<Vec<Value>> {
    heads(s, id, None)
}

fn mapping(values: &[usize]) -> Result<[usize; 4]> {
    let map: [usize; 4] = values.try_into().context("需明确指定 U1 喷头映射")?;
    let mut sorted = map;
    sorted.sort();
    ensure!(sorted == [0, 1, 2, 3], "U1 喷头编号重复或越界");
    Ok(map)
}

pub fn print(s: &Shared, id: &str, item: &Entry, sha: &str, values: &[usize]) -> Result<String> {
    let map = mapping(values)?;
    let link = Link::load(s, id)?;
    let file = target(&link, item)?;
    ensure!(
        s.cloud.u1_sending.lock().unwrap().insert(link.address),
        "该 U1 正在接收其他任务"
    );
    let result = (|| {
        inspect(&link)?;
        let work = tempfile::tempdir_in(s.home.join(".local"))?;
        let path = download(&link, &file, work.path())?;
        let mut slice = Slice::read(&path, None)?;
        ensure!(
            slice.checksum == sha
                && entries(&link)?.iter().any(|v| v.path == item.path
                    && v.size == item.size
                    && v.modified == item.modified),
            "U1 文件已更改，请重新选择"
        );
        let current = Link::load(s, id)?;
        ensure!(
            current.u1
                && current.address == link.address
                && current.base == link.base
                && current.api_key == link.api_key,
            "U1 连接信息已变化，请重新选择"
        );
        slice.mapping = Some(map);
        slice.preflight(&inspect(&link)?, &item.path)?;
        start(&link, &item.path, &slice)
    })();
    s.cloud.u1_sending.lock().unwrap().remove(&link.address);
    result
}

#[test]
fn rejects_duplicate_or_missing_heads() {
    assert_eq!(mapping(&[3, 0, 1, 2]).unwrap(), [3, 0, 1, 2]);
    for map in [&[3, 3, 1, 2][..], &[0, 1, 2], &[0, 1, 2, 4]] {
        assert!(mapping(map).is_err());
    }
}
