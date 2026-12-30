use anyhow::{Context, Result, ensure};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, BufReader, Read},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf, Prefix},
};
use zip::ZipArchive;

const LIMIT: u64 = 512 * 1024 * 1024;

// Keep each parent open without FILE_SHARE_DELETE while examining its children.
// FILE_FLAG_OPEN_REPARSE_POINT prevents traversal through junctions and symlinks.
fn open(path: &Path, dir: bool) -> Result<Option<File>> {
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const REPARSE_POINT: u32 = 0x400;
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
        .share_mode(if dir { 3 } else { 1 })
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let meta = file.metadata()?;
    if meta.file_attributes() & REPARSE_POINT != 0
        || (if dir { !meta.is_dir() } else { !meta.is_file() })
    {
        return Ok(None);
    }
    Ok(Some(file))
}

fn text(path: &Path) -> Result<Option<String>> {
    let Some(file) = open(path, false)? else {
        return Ok(None);
    };
    let mut value = String::new();
    file.take(8193).read_to_string(&mut value)?;
    ensure!(value.len() <= 8192, "Studio 项目记录过长。");
    Ok(Some(
        value
            .trim_start_matches('\u{feff}')
            .trim_end_matches(['\r', '\n'])
            .to_string(),
    ))
}

fn header_matches(file: impl Read, model: &str, layers: u64) -> Result<bool> {
    let mut bytes = Vec::new();
    file.take(256 * 1024).read_to_end(&mut bytes)?;
    let header = String::from_utf8_lossy(&bytes);
    let lines = header
        .lines()
        .take_while(|line| line.is_empty() || line.starts_with(';'));
    let mut machines = lines
        .clone()
        .filter_map(|s| s.strip_prefix("; printer_model = "));
    let mut counts = lines.filter_map(|s| s.strip_prefix("; total layer number: "));
    let Some(machine) = machines.next() else {
        return Ok(false);
    };
    Ok(machine.strip_prefix("Bambu Lab ").unwrap_or(machine)
        == model.strip_prefix("Bambu Lab ").unwrap_or(model)
        && counts.next().and_then(|v| v.parse::<u64>().ok()) == Some(layers)
        && machines.next().is_none()
        && counts.next().is_none())
}

// A second browser download can have " (1)" in its filename while Studio
// reports the unchanged internal 3MF Title to the printer. Never match on a
// shortened filename alone.
fn numbered_copy(stem: &str, original: &str) -> bool {
    stem.strip_prefix(original)
        .and_then(|suffix| suffix.strip_prefix(" ("))
        .and_then(|suffix| suffix.strip_suffix(')'))
        .is_some_and(|num| {
            !num.starts_with('0')
                && num.bytes().all(|b| b.is_ascii_digit())
                && num.parse::<u32>().is_ok()
        })
}

fn confirms_title(archive: &mut ZipArchive<BufReader<File>>, expected: &str) -> Result<bool> {
    const MODEL: &str = "3D/3dmodel.model";
    const MAX: u64 = 1024 * 1024;
    if archive.index_for_name(MODEL).is_none() {
        return Ok(false);
    }
    let model = archive.by_name(MODEL)?;
    if !model.is_file() || model.encrypted() || model.is_symlink() || model.size() > MAX {
        return Ok(false);
    }
    drop(model);
    let root = crate::three_mf::xml(archive, MODEL)?;
    let mut titles = root
        .children
        .iter()
        .filter_map(xmltree::XMLNode::as_element)
        .filter(|e| e.name == "metadata" && e.attributes.get("name").is_some_and(|n| n == "Title"));
    Ok(root.name == "model"
        && titles
            .next()
            .and_then(xmltree::Element::get_text)
            .as_deref()
            == Some(expected)
        && titles.next().is_none())
}

fn matching_archive(
    path: &Path,
    title: Option<&str>,
    model: &str,
    layers: u64,
    entry: &str,
) -> Result<Option<ZipArchive<BufReader<File>>>> {
    let Some(handle) = open(path, false)? else {
        return Ok(None);
    };
    ensure!(handle.metadata()?.len() <= LIMIT, "切片包超过 512 MiB。");
    let mut archive = ZipArchive::new(BufReader::new(handle))?;
    if archive.index_for_name(entry).is_none() {
        return Ok(None);
    }
    let gcode = archive.by_name(entry)?;
    ensure!(
        gcode.is_file() && !gcode.is_symlink() && gcode.size() <= LIMIT,
        "切片无效或过大。"
    );
    if !header_matches(gcode, model, layers)? {
        return Ok(None);
    }
    if let Some(expected) = title
        && !confirms_title(&mut archive, expected)?
    {
        return Ok(None);
    }
    Ok(Some(archive))
}

pub(crate) fn matches_device_project(
    path: &Path,
    title: &str,
    model: &str,
    layers: u64,
    plate: usize,
) -> Result<bool> {
    if title.is_empty() || model.is_empty() || layers == 0 || plate == 0 {
        return Ok(false);
    }
    let entry = format!("Metadata/plate_{plate}.gcode");
    Ok(matching_archive(path, Some(title), model, layers, &entry)?.is_some())
}

pub(super) fn copy_candidate(
    name: &str,
    model: &str,
    total_layers: u64,
    plate: Option<usize>,
    work: &Path,
) -> Result<Option<PathBuf>> {
    let Some(plate) = plate.filter(|p| *p > 0) else {
        return Ok(None);
    };
    if name.is_empty() || model.is_empty() || total_layers == 0 {
        return Ok(None);
    }
    let temp = PathBuf::from(env::var_os("TEMP").context("未设置本机临时目录。")?);
    if !temp.is_absolute()
        || !matches!(temp.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
    {
        return Ok(None);
    }
    scan(&temp, name, model, total_layers, plate, work).context("无法核对本机 Studio 切片。")
}

fn scan(
    temp: &Path,
    name: &str,
    model: &str,
    layers: u64,
    plate: usize,
    work: &Path,
) -> Result<Option<PathBuf>> {
    let Some(_temp) = open(temp, true)? else {
        return Ok(None);
    };
    let root = temp.join("bamboo_model");
    let Some(_root) = open(&root, true)? else {
        return Ok(None);
    };
    let entry = format!("Metadata/plate_{plate}.gcode");
    // Studio adds this exact suffix to some multi-plate MQTT task names.
    let project = name.strip_suffix(&format!("_plate_{plate}"));
    let mut candidate = None;
    for day in fs::read_dir(&root)? {
        let day = day?;
        let date = day.file_name();
        let Some(date) = date.to_str() else { continue };
        let parts: Vec<_> = date.split('_').collect();
        if !matches!(parts.as_slice(),[weekday,month,d] if weekday.len()==3 && month.len()==3 && d.len()==2 && d.parse::<u8>().is_ok())
        {
            continue;
        }
        let day = day.path();
        let Some(_day) = open(&day, true)? else {
            continue;
        };
        for session in fs::read_dir(&day)? {
            let session = session?;
            let folder = session.file_name();
            let Some((clock, rest)) = folder.to_str().and_then(|v| v.split_once('#')) else {
                continue;
            };
            let Some((pid, sequence)) = rest.split_once('#') else {
                continue;
            };
            if clock.len() != 8
                || !clock
                    .split('_')
                    .all(|s| s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit()))
                || pid.parse::<u32>().is_err()
                || sequence.parse::<u64>().is_err()
            {
                continue;
            }
            let path = session.path();
            let Some(_session) = open(&path, true)? else {
                continue;
            };
            if text(&path.join("lock.txt"))?.as_deref() != Some(pid) {
                continue;
            }
            let Some(origin) = text(&path.join("origin.txt"))? else {
                continue;
            };
            // Never open the original project path. It may be on another volume.
            let Some(stem) = Path::new(&origin).file_stem().and_then(|v| v.to_str()) else {
                continue;
            };
            let title = project.unwrap_or(name);
            let needs_title = stem != name && Some(stem) != project;
            if needs_title && !numbered_copy(stem, title) {
                continue;
            }
            let metadata = path.join("Metadata");
            let Some(_metadata) = open(&metadata, true)? else {
                continue;
            };
            let prefix = format!(".{pid}.");
            for file in fs::read_dir(&metadata)? {
                let file = file?;
                let basename = file.file_name();
                // Studio's temporary index is process-global, not the plate number.
                let index = basename
                    .to_str()
                    .and_then(|s| s.strip_prefix(&prefix))
                    .and_then(|s| s.strip_suffix(".3mf"))
                    .and_then(|s| s.parse::<u32>().ok());
                if index.is_none() {
                    continue;
                }
                let Some(archive) = matching_archive(
                    &file.path(),
                    needs_title.then_some(title),
                    model,
                    layers,
                    &entry,
                )?
                else {
                    continue;
                };
                if candidate.is_some() {
                    return Ok(None);
                }
                candidate = Some(archive);
            }
        }
    }
    let Some(mut archive) = candidate else {
        return Ok(None);
    };
    let file = archive.by_name(&entry)?;
    let size = file.size();
    let mut dest = tempfile::Builder::new()
        .prefix("studio-")
        .suffix(".gcode")
        .tempfile_in(work)?;
    let copied = io::copy(&mut file.take(LIMIT + 1), dest.as_file_mut())?;
    ensure!(copied == size, "Studio 切片长度不匹配。");
    Ok(Some(dest.keep()?.1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn numbered_download_requires_correct_internal_title() -> Result<()> {
        let name = "mc不死图腾解压按钮";
        for wrong in [" (0)", " (01)", " (-1)", " (1) copy", " 1", " (x)", " ()"] {
            assert!(!numbered_copy(&format!("{name}{wrong}"), name));
        }
        let tmp = tempfile::tempdir_in(".")?;
        let session = tmp.path().join("bamboo_model/Mon_Jan_01/12_00_00#123#45");
        let metadata = session.join("Metadata");
        fs::create_dir_all(&metadata)?;
        fs::write(
            session.join("origin.txt"),
            format!(r"D:\designs\{name} (1).3mf"),
        )?;
        fs::write(session.join("lock.txt"), "123")?;
        let package = metadata.join(".123.7.3mf");
        let data = b"; total layer number: 167\n; printer_model = Bambu Lab P3C\nG1 X3\n";
        for (title, matches) in [("other", false), ("", false), (name, true)] {
            let mut archive = zip::ZipWriter::new(File::create(&package)?);
            let options = zip::write::SimpleFileOptions::default();
            archive.start_file("Metadata/plate_1.gcode", options)?;
            archive.write_all(data)?;
            if !title.is_empty() {
                archive.start_file("3D/3dmodel.model", options)?;
                write!(
                    archive,
                    r#"<model><metadata name="Title">{title}</metadata></model>"#
                )?;
            }
            drop(archive.finish()?);
            assert_eq!(
                matches_device_project(&package, name, "P3C", 167, 1)?,
                matches
            );
            assert!(!matches_device_project(&package, name, "P3C", 167, 2)?);
            assert!(!matches_device_project(&package, name, "P3C", 166, 1)?);
            assert!(!matches_device_project(&package, name, "A1", 167, 1)?);
            for (task, model, layers, allowed) in [
                (name, "Bambu Lab P3C", 167, matches),
                ("mc不死图腾解压按钮_plate_1", "P3C", 167, matches),
                (name, "A1", 167, false),
                (name, "P3C", 168, false),
            ] {
                let found = scan(tmp.path(), task, model, layers, 1, tmp.path())?;
                assert_eq!(found.is_some(), allowed);
            }
        }
        Ok(())
    }
    #[test]
    fn requires_unique_project_plate_model_and_layers() -> Result<()> {
        let tmp = tempfile::tempdir_in(".")?;
        let session = tmp.path().join("bamboo_model/Mon_Jan_01/12_00_00#123#45");
        let metadata = session.join("Metadata");
        fs::create_dir_all(&metadata)?;
        fs::write(session.join("origin.txt"), r"D:\designs\样例_v2.1.3mf")?;
        fs::write(session.join("lock.txt"), "123")?;
        let package = metadata.join(".123.7.3mf");
        let mut archive = zip::ZipWriter::new(File::create(&package)?);
        archive.start_file(
            "Metadata/plate_1.gcode",
            zip::write::SimpleFileOptions::default(),
        )?;
        let data = b"; total layer number: 74\n; printer_model = Bambu Lab P3C\nG1 X3\n";
        archive.write_all(data)?;
        drop(archive.finish()?);
        let find = |name: &str, model: &str, layers, plate| {
            scan(tmp.path(), name, model, layers, plate, tmp.path())
        };
        assert!(find("样例", "P3C", 74, 1)?.is_none());
        assert!(find("样例_v2.1", "P3C", 74, 8)?.is_none());
        assert!(find("样例_v2.1", "A1", 74, 1)?.is_none());
        assert!(find("样例_v2.1", "P3C", 75, 1)?.is_none());
        assert!(find("样例_v2.1_plate_2", "P3C", 74, 1)?.is_none());
        assert!(find("样例_v2.1_plate_1", "P3C", 74, 1)?.is_some());
        let output = find("样例_v2.1", "Bambu Lab P3C", 74, 1)?.unwrap();
        assert_eq!(fs::read(output)?, data);
        fs::copy(package, metadata.join(".123.8.3mf"))?;
        assert!(find("样例_v2.1", "P3C", 74, 1)?.is_none());
        Ok(())
    }
}
