//! Kobra X machine-specific settings and startup checks for the shared Orca CLI.
use super::*;

mod profile;

pub const MODEL: &str = "Anycubic Kobra X";
pub const NOTICE: &str =
    "已用 Kobra X 0.4 mm 配置切片。发送前请核对实际喷嘴、纹理 PEI 板和耗材颜色。";

pub(super) fn config(
    src: &Value,
    materials: &[(String, String)],
    changes: &Value,
) -> Result<Value> {
    let cfg = profile::config(src, materials, changes)?;
    ensure!(
        cfg["printer_model"] == MODEL
            && cfg["nozzle_diameter"] == json!(["0.4"])
            && cfg["gcode_flavor"] == "klipper"
            && cfg["printable_area"] == json!(["0x0", "260x0", "260x260", "0x260"]),
        "Kobra X 机型、喷嘴或打印区域配置不符。"
    );
    Ok(cfg)
}

pub(super) fn startup(code: &str, profile: &Value) -> Result<f64> {
    let (bed, hotend) = code
        .strip_prefix("G9111 bedTemp=")
        .and_then(|line| line.split_once(" extruderTemp="))
        .context("Kobra X 启动温度参数不完整。")?;
    let bed = bed.parse::<f64>()?;
    let hotend = hotend.parse::<f64>()?;
    let temps = profile["nozzle_temperature_initial_layer"]
        .as_array()
        .context("缺少 Kobra X 首层喷嘴温度。")?;
    ensure!(
        bed > 0. && hotend > 0. && temps.iter().any(|v| numeric(v).ok() == Some(hotend)),
        "Kobra X 启动温度与切片配置不符。"
    );
    Ok(bed)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn kx_startup_requires_the_machine_macro_and_profile_temperature() -> Result<()> {
        let cfg = json!({"nozzle_temperature_initial_layer":["220"]});
        assert_eq!(startup("G9111 bedTemp=60 extruderTemp=220", &cfg)?, 60.);
        for bad in [
            "PRINT_START",
            "G9111 bedTemp=0 extruderTemp=220",
            "G9111 bedTemp=60 extruderTemp=250",
            "G9111 bedTemp=60",
        ] {
            assert!(startup(bad, &cfg).is_err());
        }
        Ok(())
    }

    #[test]
    #[ignore = "设置 PRINTDOCK_TEST_KX_3MF 为可信的 A1 工程，第 1 盘有编号 8 的垫片"]
    fn installed_kx_three_copies() -> Result<()> {
        let source = std::env::var("PRINTDOCK_TEST_KX_3MF")?;
        let dir = tempfile::tempdir()?;
        let orca = u1::executable().context("未安装 Snapmaker Orca")?;
        let (info, stats) = u1::build(
            Path::new(&source),
            dir.path(),
            &orca,
            1,
            &[Pick {
                id: "8".into(),
                copies: 3,
            }],
            &json!({}),
            u1::Target::Kx,
        )?;
        assert_eq!(info["machine"], MODEL);
        assert_eq!(info["nozzle"], "0.4");
        assert_eq!(info["plates"][0]["objects"][0]["count"], 3);
        assert_eq!(stats["printable"], true);
        let tools = u1::kx_materials(
            &dir.path().join("result.3mf"),
            Some(&dir.path().join("plate_1.gcode")),
        )?;
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].id, 1);
        assert_eq!(tools[0].material, "PLA");
        assert!(stats["seconds"].as_u64().is_some_and(|s| s > 0));
        let mut z = open(&dir.path().join("result.3mf"))?;
        let cfg = super::super::config(&mut z)?;
        assert_eq!(cfg["printer_model"], MODEL);
        assert!(
            cfg["machine_start_gcode"]
                .as_str()
                .is_some_and(|s| s.starts_with("G9111 "))
        );
        let mut gcode = String::new();
        z.by_name("Metadata/plate_1.gcode")?
            .read_to_string(&mut gcode)?;
        assert!(gcode.lines().any(|l| l.starts_with("G9111 bedTemp=")));
        assert!(
            !gcode
                .lines()
                .any(|l| l.starts_with("PRINT_START") || l.starts_with("M620 "))
        );
        Ok(())
    }
}
