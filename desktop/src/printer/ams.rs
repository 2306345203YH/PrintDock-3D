use super::{Live, Shared, project, text_value, writable};
use crate::three_mf::Filament;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;

#[derive(Debug, Serialize)]
pub struct Slot {
    ams_id: u8,
    slot_id: u8,
    material: String,
    color: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Selection {
    id: usize,
    ams_id: u8,
    slot_id: u8,
    color: String,
}

fn number(data: &Value) -> Option<u8> {
    text_value(data)?.parse().ok()
}

// Only conventional four-slot AMS / AMS lite units use the 4 * unit + tray address.
fn slots(live: &Live) -> Vec<Slot> {
    let mut out = Vec::new();
    let Some(ams) = live.report.get("ams") else {
        return out;
    };
    let Some(units) = ams["ams"].as_array() else {
        return out;
    };
    let present = ams["tray_exist_bits"]
        .as_str()
        .and_then(|s| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok());
    for unit in units {
        let Some(ams_id @ 0..=3) = number(&unit["id"]) else {
            continue;
        };
        let Some(trays) = unit["tray"].as_array() else {
            continue;
        };
        for tray in trays {
            let Some(slot_id @ 0..=3) = number(&tray["id"]) else {
                continue;
            };
            if present.is_some_and(|mask| mask & (1 << (ams_id * 4 + slot_id)) == 0) {
                continue;
            }
            let Some(material) = tray["tray_type"].as_str().filter(|s| !s.is_empty()) else {
                continue;
            };
            let Some(color) = tray["tray_color"]
                .as_str()
                .filter(|s| matches!(s.len(), 6 | 8) && s.bytes().all(|b| b.is_ascii_hexdigit()))
            else {
                continue;
            };
            out.push(Slot {
                ams_id,
                slot_id,
                material: material.to_owned(),
                color: format!("#{}", color[..6].to_ascii_uppercase()),
            });
        }
    }
    out
}

fn enough(tools: &[Filament], slots: &[Slot]) -> Result<()> {
    if tools.len() > 1 {
        for t in tools {
            let needed = tools.iter().filter(|f| f.material == t.material).count();
            let count = slots
                .iter()
                .filter(|slot| slot.material == t.material)
                .count();
            ensure!(
                count >= needed,
                "需要 {needed} 个 {} 料槽，AMS 目前报告 {count} 个",
                t.material
            );
        }
    }
    Ok(())
}

pub(crate) fn missing_card(serial: &str, card: &Value) -> bool {
    card == false
        && ["039", "030", "01P", "01S"]
            .iter()
            .any(|p| serial.starts_with(p))
}
fn storage(live: &Live, serial: &str) -> Result<()> {
    if let Some(card) = live.report.get("sdcard") {
        ensure!(
            !missing_card(serial, card),
            "未检测到存储卡，请在设备上确认存储卡状态"
        );
    }
    Ok(())
}

pub fn options(
    s: &Shared,
    id: &str,
    machine: &str,
    nozzle: &str,
    tools: &[Filament],
) -> Result<Vec<Slot>> {
    let link = writable(s, id)?;
    check_machine(&link.serial, machine)?;
    let live = link.live.lock().unwrap();
    live.check_ready(nozzle)?;
    let available = slots(&live);
    enough(tools, &available)?;
    storage(&live, &link.serial)?;
    Ok(available)
}

pub(crate) fn check_machine(serial: &str, machine: &str) -> Result<&'static str> {
    let &(_, code, model) = super::MODELS
        .iter()
        .find(|(prefix, _, _)| serial.starts_with(prefix))
        .context("无法识别设备型号")?;
    ensure!(
        matches!(
            code,
            "BL-P001" | "BL-P002" | "C13" | "C11" | "C12" | "N1" | "N2S" | "N7" | "O1S"
        ),
        "该机型的喷头与进料映射暂不支持直发"
    );
    let key = super::model_key(machine);
    ensure!(
        key == super::model_key(code) || key == super::model_key(model),
        "切片机型与目标 Bambu Lab {model} 不匹配"
    );
    Ok(code)
}

pub struct Plan {
    pub tools: Vec<Filament>,
    pub count: usize,
    pub selected: Vec<Selection>,
}

impl Plan {
    fn apply(&self, available: &[Slot], data: &mut Value) -> Result<()> {
        ensure!(
            !self.tools.is_empty() && (1..=64).contains(&self.count),
            "缺少切片用料"
        );
        let external = self.selected.is_empty();
        ensure!(
            (external && self.tools.len() == 1) || self.selected.len() == self.tools.len(),
            "请为每种耗材选择一个 AMS 料槽"
        );
        let mut flat = vec![-1i32; self.count];
        let mut detail = vec![json!({"ams_id":255,"slot_id":255}); self.count];
        let mut assigned = HashSet::new();
        for tool in &self.tools {
            ensure!((1..=self.count).contains(&tool.id), "耗材编号超出工程范围");
            let i = tool.id - 1;
            if external {
                detail[i] = json!({"ams_id":255,"slot_id":0});
                continue;
            }
            let choice = self
                .selected
                .iter()
                .find(|m| m.id == tool.id)
                .context("缺少切片耗材的 AMS 映射")?;
            let slot = available
                .iter()
                .find(|s| s.ams_id == choice.ams_id && s.slot_id == choice.slot_id)
                .context("所选料槽不可用，请刷新打印机状态")?;
            ensure!(
                assigned.insert((slot.ams_id, slot.slot_id)),
                "不同耗材不能共用同一料槽"
            );
            ensure!(
                slot.material == tool.material && slot.color == choice.color,
                "料槽材料或颜色已变动，请重新选择"
            );
            flat[i] = i32::from(slot.ams_id) * 4 + i32::from(slot.slot_id);
            detail[i] = json!({"ams_id":slot.ams_id,"slot_id":slot.slot_id});
        }
        data["use_ams"] = json!(!external);
        data["ams_mapping"] = json!(flat);
        data["ams_mapping2"] = json!(detail);
        Ok(())
    }

    pub fn validate(&self, s: &Shared, id: &str, machine: &str, nozzle: &str) -> Result<()> {
        let available = options(s, id, machine, nozzle, &self.tools)?;
        self.apply(&available, &mut json!({}))
    }

    pub(super) fn payload(
        &self,
        live: &Live,
        serial: &str,
        machine: &str,
        name: &str,
    ) -> Result<Value> {
        let mut result = project(serial, machine, name)?;
        storage(live, serial)?;
        self.apply(&slots(live), &mut result["print"])?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn setup() -> (Plan, Live) {
        let mut live = Live::default();
        live.report.insert(
            "ams".into(),
            json!({"tray_exist_bits":"0009","ams":[{"id":"0","tray":[
                {"id":"0","tray_type":"PLA","tray_color":"000000FF"},
                {"id":"1","tray_type":"PLA","tray_color":"FFFFFF00"},
                {"id":"3","tray_type":"PLA","tray_color":"F4A925FF"}
            ]}]}),
        );
        (
            Plan {
                count: 6,
                tools: vec![
                    Filament {
                        id: 1,
                        material: "PLA".into(),
                        color: "#F4A925".into(),
                    },
                    Filament {
                        id: 3,
                        material: "PLA".into(),
                        color: "#000000".into(),
                    },
                ],
                selected: vec![
                    Selection {
                        id: 3,
                        ams_id: 0,
                        slot_id: 0,
                        color: "#000000".into(),
                    },
                    Selection {
                        id: 1,
                        ams_id: 0,
                        slot_id: 3,
                        color: "#F4A925".into(),
                    },
                ],
            },
            live,
        )
    }
    #[test]
    fn sparse_filaments_use_original_indices_with_unassigned_gaps() -> Result<()> {
        let (plan, live) = setup();
        assert_eq!(slots(&live).len(), 2);
        let result = plan.payload(
            &live,
            "039000",
            "A1",
            "abcdef1234567890abcdef1234567890.gcode.3mf",
        )?;
        let p = &result["print"];
        assert_eq!(p["use_ams"], true);
        assert_eq!(p["ams_mapping"], json!([3, -1, 0, -1, -1, -1]));
        assert_eq!(p["ams_mapping2"][2], json!({"ams_id":0,"slot_id":0}));
        assert_eq!(p["ams_mapping2"][1], json!({"ams_id":255,"slot_id":255}));
        Ok(())
    }
    #[test]
    fn no_silent_external_or_unknown_changed_duplicate_trays() {
        let (mut plan, live) = setup();
        let available = slots(&live);
        assert!(plan.apply(&[], &mut json!({})).is_err());
        plan.tools[0].material = "PETG".into();
        assert!(plan.apply(&available, &mut json!({})).is_err());
        plan.tools[0].material = "PLA".into();
        plan.selected[0].color = "#123456".into();
        assert!(plan.apply(&available, &mut json!({})).is_err());
        plan.selected[0].slot_id = 3;
        plan.selected[0].color = "#F4A925".into();
        assert!(plan.apply(&available, &mut json!({})).is_err());
        plan.selected.clear();
        assert!(plan.apply(&available, &mut json!({})).is_err());
        plan.tools.truncate(1);
        assert!(plan.apply(&[], &mut json!({})).is_ok());
    }
}
