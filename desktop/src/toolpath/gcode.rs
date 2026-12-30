//! Extrusion-only preview. The input is treated as data and is never executed.
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use std::{
    f64::consts::TAU,
    fs::File,
    io::{BufRead, BufReader, Read},
    path::Path,
};
use zip::ZipArchive;

const MAX_GCODE: u64 = 512 * 1024 * 1024;
const MAX_SEGMENTS: usize = 2_500_000;
const MAX_LINE: u64 = 1024 * 1024;

#[derive(Serialize, Debug)]
pub(super) struct Layer {
    number: usize,
    z: f32,
    start: usize,
    count: usize,
}
#[derive(Default, Debug)]
pub(super) struct Paths {
    pub layers: Vec<Layer>,
    pub points: Vec<u8>,
}
type Point = [f64; 3];
impl Paths {
    fn begin(&mut self, z: f64) -> Result<()> {
        let number = self.layers.len() + 1;
        ensure!(number <= 50_000, "切片层数超过预览上限");
        self.layers.push(Layer {
            number,
            z: z as f32,
            start: self.points.len() / 24,
            count: 0,
        });
        Ok(())
    }
    fn segment(&mut self, a: Point, b: Point) -> Result<()> {
        if a == b {
            return Ok(());
        }
        ensure!(
            self.points.len() / 24 < MAX_SEGMENTS,
            "刀路超过 250 万段，请使用切片软件查看"
        );
        for n in a.into_iter().chain(b) {
            ensure!(n.is_finite() && n.abs() <= 100_000.0, "切片坐标超出范围");
            self.points.extend_from_slice(&(n as f32).to_le_bytes());
        }
        self.layers.last_mut().context("缺少刀路层号")?.count += 1;
        Ok(())
    }
    // Approximate extruding XY arcs, preserving the commanded endpoint and Z.
    fn arc(&mut self, from: Point, to: Point, cw: bool, p: &Words) -> Result<()> {
        let dx = to[0] - from[0];
        let dy = to[1] - from[1];
        let (i, j) = if let Some(radius) = p.r {
            let d = dx.hypot(dy);
            ensure!(d > 0. && radius.abs() * 2. + 0.02 >= d, "圆弧半径无效");
            let h = (radius * radius - d * d / 4.).max(0.).sqrt() / d
                * if cw ^ (radius < 0.) { -1. } else { 1. };
            (dx / 2. - dy * h, dy / 2. + dx * h)
        } else {
            ensure!(p.i.is_some() || p.j.is_some(), "切片圆弧缺少圆心");
            // G-code specifies zero offset for an omitted I or J axis.
            (p.i.unwrap_or_default(), p.j.unwrap_or_default())
        };
        let radius = i.hypot(j);
        ensure!(radius > 0. && radius.is_finite(), "无效圆心");
        let start = (-j).atan2(-i);
        let delta = (dy - j).atan2(dx - i) - start;
        let sweep = if dx == 0. && dy == 0. {
            if cw { -TAU } else { TAU }
        } else if cw {
            -(-delta).rem_euclid(TAU)
        } else {
            delta.rem_euclid(TAU)
        };
        let steps = ((sweep.abs() * radius / 0.5).ceil() as usize).clamp(3, 1024);
        let mut prev = from;
        for k in 1..steps {
            let t = k as f64 / steps as f64;
            let angle = start + sweep * t;
            let mid = [
                from[0] + i + radius * angle.cos(),
                from[1] + j + radius * angle.sin(),
                from[2] + (to[2] - from[2]) * t,
            ];
            self.segment(prev, mid)?;
            prev = mid;
        }
        self.segment(prev, to)
    }
}

#[derive(Default)]
struct Words {
    xyz: [Option<f64>; 3],
    e: Option<f64>,
    i: Option<f64>,
    j: Option<f64>,
    r: Option<f64>,
}
fn words(mut s: &str) -> Result<Words> {
    let mut p = Words::default();
    while !s.is_empty() {
        let b = s.as_bytes()[0].to_ascii_uppercase();
        if !b.is_ascii_alphabetic() {
            break;
        }
        s = &s[1..];
        let end = s
            .bytes()
            .take_while(|v| v.is_ascii_digit() || matches!(v, b'.' | b'-' | b'+'))
            .count();
        let field = match b {
            b'X' => Some(&mut p.xyz[0]),
            b'Y' => Some(&mut p.xyz[1]),
            b'Z' => Some(&mut p.xyz[2]),
            b'E' => Some(&mut p.e),
            b'I' => Some(&mut p.i),
            b'J' => Some(&mut p.j),
            b'R' => Some(&mut p.r),
            _ => None,
        };
        if let Some(field) = field {
            let n = s[..end].parse::<f64>().context("G-code 运动参数无效")?;
            ensure!(n.is_finite(), "无效运动参数");
            *field = Some(n);
        }
        s = s[end..].trim_start();
    }
    Ok(p)
}
#[derive(Default)]
struct Parser {
    paths: Paths,
    pos: Point,
    extruder: f64,
    relative: bool,
    relative_e: Option<bool>,
    explicit: bool,
    explicit_z: bool,
    skip: bool,
    declared: Option<usize>,
}
impl Parser {
    fn comment(&mut self, text: &str) -> Result<()> {
        let (tag, value) = text
            .split_once(':')
            .map_or((text, ""), |(k, v)| (k.trim(), v.trim()));
        if matches!(tag, "CHANGE_LAYER" | "LAYER_CHANGE" | "LAYER") {
            if !self.explicit {
                // Discard startup purge lines once real slicer markers appear.
                self.paths = Paths::default();
                self.explicit = true;
            }
            self.skip = false;
            self.explicit_z = false;
            self.paths.begin(self.pos[2])?;
        } else if matches!(tag, "Z" | "Z_HEIGHT")
            && self.explicit
            && let Some(layer) = self.paths.layers.last_mut()
        {
            let z = value.parse::<f32>().context("切片 Z 高度无效")?;
            ensure!(z.is_finite(), "切片 Z 高度无效");
            layer.z = z;
            self.explicit_z = true;
        } else if matches!(tag, "total layer number" | "LAYER_COUNT") {
            self.declared = Some(value.parse().context("切片层数格式无效")?);
        } else if matches!(tag, "FEATURE" | "TYPE") {
            self.skip = matches!(value, "Custom" | "Custom G-code");
        }
        Ok(())
    }
    fn line(&mut self, s: &str) -> Result<()> {
        if let Some(text) = s.strip_prefix(';') {
            return self.comment(text.trim());
        }
        let code = s.split(';').next().context("缺少 G-code")?.trim();
        let code = if code.starts_with('N') {
            code.trim_start_matches('N')
                .trim_start_matches(|c: char| c.is_ascii_digit())
                .trim_start()
        } else {
            code
        };
        let Some(first) = code.as_bytes().first().map(u8::to_ascii_uppercase) else {
            return Ok(());
        };
        if !matches!(first, b'G' | b'M') {
            return Ok(());
        }
        let len = 1 + code[1..].bytes().take_while(u8::is_ascii_digit).count();
        let Ok(op) = code[1..len].parse::<u16>() else {
            return Ok(());
        };
        let args = code[len..].trim_start();
        if args.starts_with('.') {
            return Ok(());
        }
        match (first, op) {
            (b'G', 90) => self.relative = false,
            (b'G', 91) => self.relative = true,
            (b'M', 82) => self.relative_e = Some(false),
            (b'M', 83) => self.relative_e = Some(true),
            (b'G', 20) => bail!("暂不支持英寸制 G-code"),
            (b'G', 92) => {
                let p = words(args)?;
                for (dst, value) in self.pos.iter_mut().zip(p.xyz) {
                    if let Some(v) = value {
                        *dst = v;
                    }
                }
                if let Some(e) = p.e {
                    self.extruder = e
                }
            }
            (b'G', 0..=3) => {
                let p = words(args)?;
                let from = self.pos;
                for (dst, value) in self.pos.iter_mut().zip(p.xyz) {
                    if let Some(v) = value {
                        *dst = if self.relative { *dst + v } else { v }
                    }
                }
                let Some(e) = p.e else { return Ok(()) };
                let amount = if self.relative_e.unwrap_or(self.relative) {
                    e
                } else {
                    e - self.extruder
                };
                self.extruder += amount;
                if self.skip || amount <= 0. || (op < 2 && from[..2] == self.pos[..2]) {
                    return Ok(());
                }
                if !self.explicit
                    && self
                        .paths
                        .layers
                        .last()
                        .is_none_or(|l| self.pos[2] > l.z as f64 + 0.01)
                {
                    self.paths.begin(self.pos[2])?;
                } else if self.explicit
                    && !self.explicit_z
                    && let Some(layer) = self.paths.layers.last_mut()
                    && layer.count == 0
                {
                    // Cura's LAYER marker precedes the Z move and may omit a Z tag.
                    layer.z = self.pos[2] as f32;
                }
                if op >= 2 {
                    self.paths.arc(from, self.pos, op == 2, &p)?
                } else {
                    self.paths.segment(from, self.pos)?
                }
            }
            _ => {}
        }
        Ok(())
    }
}
fn parse(input: impl Read) -> Result<Paths> {
    let mut reader = BufReader::new(input.take(MAX_GCODE + 1));
    let mut state = Parser::default();
    let mut buf = Vec::new();
    let mut size = 0;
    loop {
        buf.clear();
        let n = reader
            .by_ref()
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        ensure!(
            n as u64 <= MAX_LINE && size <= MAX_GCODE,
            "切片超过预览大小限制"
        );
        ensure!(!buf.contains(&0), "仅支持文本 G-code");
        let line = String::from_utf8_lossy(&buf);
        state.line(line.trim().trim_start_matches('\u{feff}'))?;
    }
    ensure!(!state.paths.points.is_empty(), "没有找到可显示的挤出刀路");
    if let Some(n) = state.declared {
        ensure!(
            n == state.paths.layers.len(),
            "切片标注 {n} 层，读到 {} 层，无法可靠定位",
            state.paths.layers.len()
        );
    }
    Ok(state.paths)
}

pub(super) fn load(path: &Path, plate: Option<usize>) -> Result<Paths> {
    let mut file = BufReader::new(File::open(path)?);
    if !file.fill_buf()?.starts_with(b"PK") {
        return parse(file);
    }
    let mut zip = ZipArchive::new(file).context("无效的 3MF 压缩包")?;
    ensure!(zip.len() <= 4096, "工程条目过多");
    let files: Vec<_> = zip
        .file_names()
        .filter(|name| name.to_ascii_lowercase().ends_with(".gcode"))
        .map(str::to_owned)
        .collect();
    ensure!(
        !files.is_empty(),
        "该 3MF 只有模型，请选择切片后的 3MF 或 G-code"
    );
    let name = match plate {
        Some(n) => files
            .iter()
            .find(|file| file.eq_ignore_ascii_case(&format!("Metadata/plate_{n}.gcode")))
            .with_context(|| format!("未找到第 {n} 盘的 G-code"))?,
        None if files.len() == 1 => &files[0],
        _ => bail!("文件内有多个切片，请指定盘号"),
    };
    let entry = zip.by_name(name)?;
    ensure!(
        !entry.is_symlink() && !entry.encrypted() && entry.size() <= MAX_GCODE,
        "该切片不可读取或超过 512 MB"
    );
    parse(entry)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};

    fn segment(paths: &Paths, index: usize) -> [f32; 6] {
        let bytes = &paths.points[index * 24..][..24];
        std::array::from_fn(|i| f32::from_le_bytes(bytes[i * 4..][..4].try_into().unwrap()))
    }

    #[test]
    fn absolute_and_relative_moves_track_extrusion_resets() -> Result<()> {
        let paths = parse(
            &b"G90\nM82\nG0 X2 Y1 Z0.2\nG1 X5 E3\nG1 X6 E2\nG92 E0\n\
                            G1 X7 E1\nM83\nG91\nG1 X-2 Y3 E0.2\nG1 E-0.5\nG1 X1 E0\n"[..],
        )?;
        assert_eq!(paths.layers.len(), 1);
        assert_eq!(paths.layers[0].count, 3);
        assert_eq!(segment(&paths, 0), [2., 1., 0.2, 5., 1., 0.2]);
        assert_eq!(segment(&paths, 1), [6., 1., 0.2, 7., 1., 0.2]);
        assert_eq!(segment(&paths, 2), [7., 1., 0.2, 5., 4., 0.2]);
        Ok(())
    }

    #[test]
    fn implicit_layers_ignore_z_hops_and_travel() -> Result<()> {
        let paths = parse(
            &b"M83\nG0 Z0.2\nG1 X1 E1\nG0 Z1\nG0 X4\nG0 Z0.2\n\
                            G1 X5 E1\nG1 Z0.4 E1\nG1 X7 E1\n"[..],
        )?;
        assert_eq!(paths.layers.len(), 2);
        assert_eq!(paths.layers[0].count, 2);
        assert_eq!(paths.layers[1].start, 2);
        assert_eq!(paths.layers[1].z, 0.4);
        assert_eq!(segment(&paths, 1), [4., 0., 0.2, 5., 0., 0.2]);
        Ok(())
    }

    #[test]
    fn marker_without_z_uses_first_printed_move_but_respects_declared_z() -> Result<()> {
        let paths = parse(
            &b"M83\nG1 X1 E1\n;LAYER_COUNT:3\n;LAYER:0\nG0 Z1\nG1 Z0.2\n\
                            G1 X2 E1\nG1 X3 Z0.25 E1\n;LAYER:1\n;Z:0.4\nG1 X4 Z0.45 E1\n\
                            ;LAYER:2\nG0 Z0.9\nG0 Z0.6\nG1 X5 E1\n"[..],
        )?;
        assert_eq!(
            paths.layers.iter().map(|l| l.z).collect::<Vec<_>>(),
            [0.2, 0.4, 0.6]
        );
        assert_eq!(paths.layers[0].start, 0);
        assert_eq!(paths.layers[0].count, 2);
        assert_eq!(paths.layers[2].start, 3);
        Ok(())
    }

    #[test]
    fn rejects_empty_travel_and_purge_only_inputs() {
        for input in [
            "",
            "G0 X2\nG1 Z1 E1\nG1 E2\nG1 X3 E1",
            "G1 X5 E1\n;LAYER:0\n;TYPE:Custom\nG1 X10 E2",
        ] {
            assert!(
                parse(input.as_bytes())
                    .unwrap_err()
                    .to_string()
                    .contains("没有找到")
            );
        }
    }

    #[test]
    fn arcs_preserve_direction_endpoints_and_full_circles() -> Result<()> {
        let paths = parse(&b"M83\nG0 X1 Z0.2\nG3 X-1 I-1 E1\nG2 X1 R1 E1\nG2 I-1 E1"[..])?;
        // The first two semicircles traverse the upper half in opposite directions.
        let half = (std::f64::consts::PI / 0.5).ceil() as usize;
        assert!(segment(&paths, 0)[4] > 0.);
        assert_eq!(&segment(&paths, half - 1)[3..], &[-1., 0., 0.2]);
        assert!(segment(&paths, half)[4] > 0.);
        assert_eq!(&segment(&paths, half * 2 - 1)[3..], &[1., 0., 0.2]);
        assert!(segment(&paths, half * 2)[4] < 0.);
        assert_eq!(
            &segment(&paths, paths.layers[0].count - 1)[3..],
            &[1., 0., 0.2]
        );
        assert!(parse(&b"G2 X5 R1 E1"[..]).is_err());
        Ok(())
    }

    #[test]
    fn multi_plate_archive_requires_exact_plate_number() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("plates.gcode.3mf");
        let mut archive = ZipWriter::new(File::create(&path)?);
        for plate in [12, 2, 1] {
            archive.start_file(
                format!("Metadata/plate_{plate}.gcode"),
                SimpleFileOptions::default(),
            )?;
            writeln!(archive, "G1 X{plate} E1")?;
        }
        archive.finish()?;
        assert!(load(&path, None).is_err());
        assert!(load(&path, Some(3)).is_err());
        for plate in [1, 2, 12] {
            let paths = load(&path, Some(plate))?;
            assert_eq!(segment(&paths, 0)[3], plate as f32);
        }
        Ok(())
    }
}
