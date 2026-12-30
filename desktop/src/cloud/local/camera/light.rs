//! Stock U1 klippy/extras/led.py exposes control/led directly, without G-code.
use super::super::{Link, Shared, Value, json, u1};
use super::TIMEOUT;
use anyhow::{Context, Result, ensure};
use std::{collections::HashSet, io::Read, net::SocketAddr, sync::Mutex, thread, time::Duration};

#[cfg(test)]
mod tests;

const LED: &str = "led cavity_led";
const STATUS: &str = concat!(
    "/printer/objects/query?led%20cavity_led&webhooks=state&pause_resume=is_paused",
    "&machine_state_manager=main_state,action_code&print_stats=state,exception",
    "&virtual_sdcard=is_active,pl_env_valid&extruder=extruder_index&extruder1=extruder_index",
    "&extruder2=extruder_index&extruder3=extruder_index"
);

fn brightness(status: &Value) -> Result<f64> {
    let colors = status[LED]["color_data"]
        .as_array()
        .context("U1 未上报腔灯状态。")?;
    let rgba = colors
        .first()
        .and_then(Value::as_array)
        .context("U1 腔灯通道缺失。")?;
    ensure!(
        colors.len() == 1 && rgba.len() == 4 && rgba[..3].iter().all(|v| v.as_f64() == Some(0.)),
        "U1 腔灯通道与原厂配置不符。"
    );
    rgba[3]
        .as_f64()
        .filter(|v| (0.0..=1.0).contains(v))
        .context("U1 腔灯亮度不明确。")
}

fn preflight(link: &Link) -> Result<()> {
    ensure!(link.u1, "仅支持已登记的快造 U1。");
    let info = link.get("/server/info")?;
    let server = &info["result"];
    ensure!(
        server["klippy_connected"] == true
            && server["klippy_state"] == "ready"
            && server["components"]
                .as_array()
                .is_some_and(|c| c.iter().any(|v| v == "snapmakercloud")),
        "未确认快造 U1 原厂本地服务。"
    );
    let data = link.get(&format!("{STATUS}&configfile=settings"))?;
    let p = &data["result"]["status"];
    let led = &p["configfile"]["settings"][LED];
    ensure!(
        led["white_pin"] == "PA10"
            && ["red_pin", "green_pin", "blue_pin"]
                .iter()
                .all(|k| led.get(*k).is_none())
            && ["extruder", "extruder1", "extruder2", "extruder3"]
                .iter()
                .enumerate()
                .all(|(i, name)| p[*name]["extruder_index"] == i),
        "未确认 U1 原厂腔灯和四喷头配置，未开灯。"
    );
    ensure!(u1::idle(p), "U1 未确认空闲，未开灯。");
    ensure!(brightness(p)? == 0., "U1 腔灯本来已开启，未更改亮度。");
    Ok(())
}

fn verify(link: &Link, on: bool) -> Result<()> {
    let data = link.get(STATUS)?;
    let p = &data["result"]["status"];
    ensure!(
        brightness(p)? == if on { 1. } else { 0. },
        "U1 腔灯回读亮度不符。"
    );
    ensure!(!on || u1::idle(p), "U1 已不再空闲，已取消补光拍摄。");
    Ok(())
}

fn switch(link: &Link, on: bool) -> Result<()> {
    let response = link
        .http
        .post(format!("{}/printer/control/led", link.base))
        .json(&json!({"led":"cavity_led","white": if on {1.0} else {0.0}}))
        .timeout(TIMEOUT)
        .send()
        .context("U1 腔灯接口无响应。")?;
    ensure!(
        response.status().as_u16() == 200,
        "U1 原厂腔灯接口不可用（HTTP {}）。",
        response.status().as_u16()
    );
    let reply: Value = serde_json::from_reader(response.take(4096)).context("U1 腔灯回执无效。")?;
    ensure!(reply["result"]["state"] == "success", "U1 未确认腔灯操作。");
    Ok(())
}

struct Session<'a> {
    link: &'a Link,
    busy: &'a Mutex<HashSet<SocketAddr>>,
    restore: bool,
}

impl Session<'_> {
    fn off(&mut self) -> Result<()> {
        self.restore = false;
        let reply = switch(self.link, false);
        // Even if the acknowledgement is lost, verify the original state.
        let confirmed = verify(self.link, false);
        if confirmed.is_err() {
            reply?;
        }
        confirmed
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        if self.restore {
            let _ = self.off();
        }
        self.busy.lock().unwrap().remove(&self.link.address);
    }
}

pub fn with_light(
    s: &Shared,
    id: &str,
    capture: impl FnOnce() -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let link = Link::load(s, id)?;
    ensure!(
        !crate::library::pending(&s.db()?, id)?,
        "U1 有待确认的打印任务，未开灯。"
    );
    illuminated(&link, &s.cloud.u1_sending, capture)
}

fn illuminated(
    link: &Link,
    busy: &Mutex<HashSet<SocketAddr>>,
    capture: impl FnOnce() -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    ensure!(
        busy.lock().unwrap().insert(link.address),
        "U1 正在接收任务或检查盘面，未开灯。"
    );
    let mut session = Session {
        link,
        busy,
        restore: false,
    };
    preflight(link)?;
    session.restore = true;
    let result = (|| {
        switch(link, true)?;
        verify(link, true)?;
        // monitor.jpg accepts up to two seconds of age, at one-second precision.
        thread::sleep(Duration::from_millis(3100));
        verify(link, true)?;
        capture()
    })();
    session
        .off()
        .context("无法确认 U1 腔灯已恢复关闭，请在机身检查。")?;
    result
}
