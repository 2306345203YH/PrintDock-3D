//! Snapmaker Orca slices only. Upload is inert. An unknown start result is never retried.
use super::{FILE_LIMIT, Link, Shared, Uuid, Value, json};
use anyhow::{Context, Result, ensure};
use reqwest::{Url, blocking::multipart};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Read, Seek},
    net::TcpStream,
    os::windows::fs::OpenOptionsExt,
    path::Path,
    time::{Duration, Instant},
};
use tungstenite::{Message, client::IntoClientRequest, protocol::WebSocketConfig};
pub mod stored;

const CHECK: &str = concat!(
    "/printer/objects/query?machine_state_manager&webhooks=state&pause_resume=is_paused",
    "&print_stats=state,filename,exception&virtual_sdcard=is_active,pl_env_valid",
    "&print_task_config=filament_type,filament_exist,filament_color_rgba,extruder_map_table,extruders_used,auto_bed_leveling,flow_calibrate,time_lapse_camera&configfile=settings",
    "&extruder=extruder_index,state&extruder1=extruder_index,state",
    "&extruder2=extruder_index,state&extruder3=extruder_index,state"
);
const HEADS: [&str; 4] = ["extruder", "extruder1", "extruder2", "extruder3"];
const UNKNOWN: &str = "U1 启动回执不明确，请核对设备状态，勿重复发送。";

pub(super) fn job_id(name: &str) -> Option<&str> {
    let id = name.strip_prefix("PrintDock-")?.strip_suffix(".gcode")?;
    let uuid = Uuid::parse_str(id).ok()?;
    (id == uuid.simple().to_string() || id == uuid.to_string()).then_some(id)
}

fn nozzles(raw: &str) -> Result<[f64; 4]> {
    let parsed = raw
        .split('/')
        .map(|n| n.trim().parse::<f64>())
        .collect::<Result<Vec<_>, _>>()
        .context("切片喷嘴直径无效。")?;
    ensure!(
        parsed.iter().all(|&n| matches!(n, 0.2 | 0.4 | 0.6 | 0.8)),
        "U1 喷嘴规格无效。"
    );
    match parsed.as_slice() {
        [n] => Ok([*n; 4]),
        [a, b, c, d] => Ok([*a, *b, *c, *d]),
        _ => anyhow::bail!("U1 需要一个通用喷嘴规格或四个对应喷头的规格。"),
    }
}

fn inspect(link: &Link) -> Result<Value> {
    ensure!(link.u1, "请先登记 Snapmaker U1 的 Moonraker 连接。");
    let info = link.get("/server/info")?;
    let server = &info["result"];
    ensure!(
        server["klippy_connected"] == true
            && server["klippy_state"] == "ready"
            && server["components"]
                .as_array()
                .is_some_and(|c| c.iter().any(|v| v == "snapmakercloud")),
        "未确认 U1 的本地打印服务，请检查设备和固件。"
    );
    let data = link.get(CHECK)?;
    ensure!(
        idle(&data["result"]["status"]),
        "U1 未空闲或存在待处理的异常、断电续打，请先检查设备。"
    );
    Ok(data)
}

pub(super) fn idle(p: &Value) -> bool {
    let machine = &p["machine_state_manager"];
    let stats = &p["print_stats"];
    let sd = &p["virtual_sdcard"];
    p["webhooks"]["state"] == "ready"
        && machine["main_state"] == 0
        && machine["action_code"] == 0
        && matches!(
            stats["state"].as_str(),
            Some("standby" | "complete" | "cancelled")
        )
        && p["pause_resume"]["is_paused"] == false
        && sd["is_active"] == false
        && sd["pl_env_valid"] == false
        && (stats["exception"].is_null()
            || stats["exception"].as_object().is_some_and(|v| v.is_empty()))
}

fn check_head(p: &Value, i: usize, nozzle: f64) -> Result<()> {
    let head = HEADS[i];
    ensure!(
        p[head]["extruder_index"] == i && p[head]["state"] == "PARKED",
        "U1 的 T{i} 未确认停靠，请先检查喷头。"
    );
    ensure!(
        p["configfile"]["settings"][head]["nozzle_diameter"].as_f64() == Some(nozzle),
        "U1 的 T{i} 喷嘴与切片不匹配。"
    );
    ensure!(
        p["print_task_config"]["filament_exist"][i] == true,
        "U1 的 T{i} 未检测到耗材。"
    );
    Ok(())
}

pub fn u1_ready(s: &Shared, id: &str, nozzle: &str) -> Result<Vec<Value>> {
    heads(s, id, Some(nozzles(nozzle)?))
}

fn heads(s: &Shared, id: &str, sizes: Option<[f64; 4]>) -> Result<Vec<Value>> {
    let link = Link::load(s, id)?;
    ensure!(
        !s.cloud.u1_sending.lock().unwrap().contains(&link.address),
        "该 U1 正在接收其他任务。"
    );
    let data = inspect(&link)?;
    let p = &data["result"]["status"];
    let task = &p["print_task_config"];
    let heads = (0..4)
        .map(|i| {
            let nozzle = p["configfile"]["settings"][HEADS[i]]["nozzle_diameter"].as_f64();
            let ready = sizes
                .map(|a| a[i])
                .or(nozzle)
                .is_some_and(|size| check_head(p, i, size).is_ok());
            let material = task["filament_type"][i]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let color = task["filament_color_rgba"][i]
                .as_str()
                .filter(|v| v.len() == 8 && v.bytes().all(|b| b.is_ascii_hexdigit()))
                .map(|v| format!("#{}", v[..6].to_ascii_uppercase()));
            let mut head = json!({"tool":i,"material":material,"color":color,"ready":ready});
            if sizes.is_none() {
                head["nozzle"] = json!(nozzle);
            }
            head
        })
        .collect::<Vec<_>>();
    ensure!(
        heads.iter().any(|h| h["ready"] == true),
        "U1 未检测到已停靠、有料且规格相符的喷头。"
    );
    Ok(heads)
}

struct Slice {
    file: File,
    size: u64,
    checksum: String,
    nozzle: [f64; 4],
    tools: Vec<(usize, String)>,
    mapping: Option<[usize; 4]>,
    bed: Option<String>,
    colors: Option<String>,
    layers: Option<usize>,
}

impl Slice {
    fn load(path: &Path, nozzle: &str) -> Result<Self> {
        Self::read(path, Some(nozzles(nozzle)?))
    }

    fn read(path: &Path, expected: Option<[f64; 4]>) -> Result<Self> {
        let mut file = OpenOptions::new().read(true).share_mode(1).open(path)?;
        let size = file.metadata()?.len();
        ensure!(
            (1..=FILE_LIMIT).contains(&size),
            "U1 切片为空或超过 512 MiB。"
        );
        let mut reader = BufReader::new(&file);
        let mut line = Vec::new();
        let mut sha = Sha256::new();
        let mut fields = std::collections::HashMap::new();
        let mut orca = false;
        let mut selected = [false; 4];
        while reader
            .by_ref()
            .take(1024 * 1024)
            .read_until(b'\n', &mut line)?
            != 0
        {
            ensure!(
                line.len() < 1024 * 1024 && !line.contains(&0),
                "U1 切片行无效。"
            );
            sha.update(&line);
            if let Some(comment) = line.strip_prefix(b"; ") {
                let comment = std::str::from_utf8(comment)
                    .context("U1 切片注释无效。")?
                    .trim_end();
                orca |= comment.starts_with("generated by Snapmaker Orca ");
                if let Some((field, value)) = comment.split_once(" = ")
                    && matches!(
                        field,
                        "printer_model"
                            | "nozzle_diameter"
                            | "filament_type"
                            | "filament used [mm]"
                            | "curr_bed_type"
                            | "filament_colour"
                            | "total layers count"
                    )
                {
                    ensure!(
                        fields.insert(field.to_owned(), value.to_owned()).is_none(),
                        "U1 切片参数重复。"
                    );
                }
            } else if let Some(tool) = line.trim_ascii().strip_prefix(b"T")
                && tool.first().is_some_and(u8::is_ascii_digit)
            {
                let tool = tool
                    .split(u8::is_ascii_whitespace)
                    .next()
                    .context("缺少工具编号。")?;
                ensure!(
                    matches!(tool, b"0" | b"1" | b"2" | b"3"),
                    "U1 原位打印只支持 T0 至 T3。"
                );
                selected[usize::from(tool[0] - b'0')] = true;
            }
            line.clear();
        }
        ensure!(
            orca && fields
                .get("printer_model")
                .is_some_and(|v| v == "Snapmaker U1"),
            "请选择由 Snapmaker Orca 切片的 U1 文件。"
        );
        let diameters = fields
            .get("nozzle_diameter")
            .context("切片缺少喷嘴参数。")?
            .split(',')
            .collect::<Vec<_>>();
        let types = fields
            .get("filament_type")
            .context("切片缺少材料类型。")?
            .split(';')
            .collect::<Vec<_>>();
        let amounts = fields
            .get("filament used [mm]")
            .context("切片缺少各喷头耗材用量。")?
            .split(',')
            .collect::<Vec<_>>();
        ensure!(
            amounts.len() == 4 && types.len() == 4 && diameters.len() == 4,
            "U1 需要四个物理喷头的切片参数。"
        );
        let mut tools = Vec::new();
        let nozzle = nozzles(&diameters.join("/"))?;
        for (i, amount) in amounts.iter().enumerate() {
            let mm = amount.trim().parse::<f64>().context("U1 耗材用量无效。")?;
            ensure!(mm.is_finite() && mm >= 0., "U1 耗材用量无效。");
            ensure!(selected[i] == (mm > 0.), "切片 T{i} 的选用记录与用量不符。");
            if mm == 0. {
                continue;
            }
            let ty = types
                .get(i)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .context("缺少使用中喷头的耗材类型。")?;
            ensure!(
                expected.is_none_or(|a| a[i] == nozzle[i]),
                "切片 T{i} 的喷嘴直径与工程不符。"
            );
            tools.push((i, ty.to_owned()));
        }
        ensure!(!tools.is_empty(), "U1 切片没有有效的耗材用量。");
        file.rewind()?;
        Ok(Self {
            file,
            size,
            checksum: format!("{:x}", sha.finalize()),
            nozzle,
            tools,
            mapping: None,
            bed: fields.remove("curr_bed_type"),
            colors: fields.remove("filament_colour"),
            layers: fields
                .get("total layers count")
                .map(|v| v.parse())
                .transpose()?,
        })
    }

    fn physical(&self, i: usize) -> usize {
        self.mapping.map_or(i, |map| map[i])
    }

    fn preflight(&self, data: &Value, name: &str) -> Result<()> {
        let p = &data["result"]["status"];
        ensure!(
            self.mapping.is_some() || p["print_stats"]["filename"] != name,
            "U1 已有该任务，请勿重复发送。"
        );
        let task = &p["print_task_config"];
        for &(logical, ref material) in &self.tools {
            let i = self.physical(logical);
            check_head(p, i, self.nozzle[logical])?;
            ensure!(
                task["filament_type"][i]
                    .as_str()
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case(material)),
                "U1 的 T{i} 材料与切片不匹配，请确认喷头顺序和材料。"
            );
        }
        Ok(())
    }

    fn upload(&self, link: &Link, name: &str) -> Result<()> {
        let dest = format!("{}/server/files/gcodes/{name}", link.base);
        let existing = link
            .http
            .get(dest)
            .header("Range", "bytes=0-0")
            .send()
            .context("无法检查 U1 文件名。")?;
        ensure!(
            existing.status().as_u16() == 404,
            "U1 上已有同名文件或无法确认，请勿覆盖。"
        );
        let part = multipart::Part::reader_with_length(self.file.try_clone()?, self.size)
            .file_name(name.to_owned())
            .mime_str("application/octet-stream")?;
        let form = multipart::Form::new()
            .text("root", "gcodes")
            .text("print", "false")
            .text("checksum", self.checksum.clone())
            .part("file", part);
        let response = link
            .http
            .post(format!("{}/server/files/upload", link.base))
            .timeout(Duration::from_secs(180))
            .multipart(form)
            .send()
            .context("U1 文件上传失败，未发送启动请求。")?;
        ensure!(
            response.status().as_u16() == 201,
            "U1 未确认文件上传，已取消启动。"
        );
        let result: Value = serde_json::from_reader(BufReader::new(response.take(65536)))
            .context("U1 未返回有效上传回执。")?;
        let item = &result["item"];
        ensure!(
            result["action"] == "create_file"
                && item["root"] == "gcodes"
                && item["path"] == name
                && item["size"] == self.size
                && result["print_started"] == false
                && result["print_queued"] == false,
            "U1 上传回执不符合预期，已停止操作，请核对设备。"
        );
        Ok(())
    }
}

type Socket = tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>;

fn rpc(ws: &mut Socket, method: &str, params: Value) -> Option<Value> {
    let id = (Uuid::new_v4().as_u128() % 1_000_000_000) as u64 + 1;
    let msg = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
    ws.send(Message::text(msg.to_string())).ok()?;
    let deadline = Instant::now() + Duration::from_secs(45);
    while Instant::now() < deadline {
        let message = ws.read().ok()?;
        if message.is_close() {
            return None;
        }
        if !message.is_text() {
            continue;
        }
        let reply: Value = serde_json::from_slice(&message.into_data()).ok()?;
        if reply["id"] == id && reply["jsonrpc"] == "2.0" {
            return Some(reply);
        }
    }
    None
}

fn accepted(reply: &Value, step: &str) -> Result<()> {
    if !reply["error"].is_null() {
        let code = reply["error"]["code"]
            .as_i64()
            .context("U1 返回无效错误代码，请检查设备状态")?;
        let reason = match code {
            -32601 => "固件不支持此接口",
            -32602 => "请求参数与固件不兼容",
            401 | 403 => "局域网连接未获授权",
            409 => "设备正忙或任务冲突",
            _ => "请检查设备上的错误提示",
        };
        anyhow::bail!("U1 {step}失败（RPC {code}），{reason}。");
    }
    match reply["result"]["state"].as_str() {
        Some("busy") => anyhow::bail!("U1 {step}时设备正忙。"),
        Some("error" | "failed") => {
            anyhow::bail!("U1 拒绝{step}，请检查机身提示。")
        }
        _ => Ok(()),
    }
}

fn missing_method(reply: &Value) -> bool {
    reply["result"].is_null()
        && reply["error"]["code"] == -32601
        && matches!(
            reply["error"]["message"].as_str(),
            Some("Method not found" | "Method not found for transport WEBSOCKET")
        )
}

// Older U1 firmware accepts the same options through the vendor's Klipper
// commands, followed by Moonraker's standard printer.print.start.
fn legacy_start(ws: &mut Socket, link: &Link, name: &str, slice: &Slice) -> Result<String> {
    slice.preflight(&inspect(link)?, name)?;
    let mut heads = Vec::new();
    let mut script = String::new();
    for &(i, _) in &slice.tools {
        let physical = slice.physical(i);
        heads.push(physical.to_string());
        script.push_str(&format!(
            "SET_PRINT_EXTRUDER_MAP CONFIG_EXTRUDER={i} MAP_EXTRUDER={physical}\n"
        ));
    }
    script.push_str(&format!("SET_PRINT_USED_EXTRUDERS EXTRUDERS={}\nSET_PRINT_PREFERENCES BED_LEVEL=1 FLOW_CALIBRATE=0 TIME_LAPSE_CAMERA=0",heads.join(",")));
    let reply = rpc(ws, "printer.gcode.script", json!({"script":script}))
        .context("U1 旧版参数设置没有回执，未请求开打。")?;
    accepted(&reply, "设置打印参数")?;
    ensure!(
        reply["result"] == "ok",
        "U1 未确认喷头与调平设置，未请求开打。"
    );

    let current = inspect(link)?;
    slice.preflight(&current, name)?;
    let config = &current["result"]["status"]["print_task_config"];
    for i in 0..4 {
        let used = slice.tools.iter().any(|(t, _)| slice.physical(*t) == i);
        let mapped = slice.tools.iter().any(|(t, _)| *t == i);
        ensure!(
            config["extruders_used"][i] == used
                && (!mapped || config["extruder_map_table"][i] == slice.physical(i)),
            "U1 喷头映射与切片不一致，未请求开打。"
        );
    }
    ensure!(
        config["auto_bed_leveling"] == true
            && config["flow_calibrate"] == false
            && config["time_lapse_camera"] == false,
        "U1 调平或校准设置回读不符，未请求开打。"
    );
    let Some(reply) = rpc(ws, "printer.print.start", json!({"filename":name})) else {
        return Ok(UNKNOWN.into());
    };
    accepted(&reply, "启动打印")?;
    if reply["result"] == "ok" {
        return Ok("U1 已通过兼容接口确认启动请求，请查看设备进度。".into());
    }
    Ok(UNKNOWN.into())
}

fn start(link: &Link, name: &str, slice: &Slice) -> Result<String> {
    let mut url = Url::parse(&format!("{}/websocket", link.base))?;
    url.set_scheme(if url.scheme() == "https" { "wss" } else { "ws" })
        .map_err(|_| anyhow::anyhow!("U1 WebSocket 地址无效。"))?;
    let mut request = url
        .as_str()
        .into_client_request()
        .context("U1 WebSocket 地址无效。")?;
    if let Some(key) = &link.api_key {
        request.headers_mut().insert("x-api-key", key.clone());
    }
    // Use the exact LAN address validated for the upload and never follow redirects.
    let stream = TcpStream::connect_timeout(&link.address, Duration::from_secs(6))?;
    stream.set_write_timeout(Some(Duration::from_secs(6)))?;
    stream.set_read_timeout(Some(Duration::from_secs(45)))?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(1024 * 1024))
        .max_frame_size(Some(1024 * 1024));
    let (mut ws, _) = tungstenite::client_tls_with_config(request, stream, Some(config), None)
        .map_err(|_| anyhow::anyhow!("U1 WebSocket 握手失败，未发送启动请求。"))?;
    let slots = slice
        .tools
        .iter()
        .map(|(i, _)| [*i, slice.physical(*i)])
        .collect::<Vec<_>>();
    let params = json!({"type":"gcode","path":name,"print_plate":1,
                  "options":{"bed_level":1,"flow_calibrate":0,"time_lapse_camera":0,"map_table":slots}});
    let Some(reply) = rpc(&mut ws, "server.files.start_local_print", params) else {
        return Ok(UNKNOWN.into());
    };
    // Only the explicit method-not-found reply proves that no start ran.
    if missing_method(&reply) {
        return legacy_start(&mut ws, link, name, slice);
    }
    accepted(&reply, "启动打印")?;
    let result = &reply["result"];
    if result["state"] == "success" && result["filename"] == name {
        return Ok("U1 已确认启动请求，请查看设备进度。".into());
    }
    Ok(UNKNOWN.into())
}

fn transfer(
    s: &Shared,
    id: &str,
    path: &Path,
    nozzle: &str,
    job: &str,
    after_upload: fn(&Link, &str, &Slice) -> Result<String>,
) -> Result<String> {
    let name = format!("PrintDock-{job}.gcode");
    ensure!(job_id(&name) == Some(job), "U1 任务编号无效。");
    let link = Link::load(s, id)?;
    ensure!(link.u1, "请先登记 Snapmaker U1 的 Moonraker 连接。");
    ensure!(
        s.cloud.u1_sending.lock().unwrap().insert(link.address),
        "该 U1 正在接收其他任务。"
    );
    let result = (|| {
        let slice = Slice::load(path, nozzle)?;
        let check = || -> Result<()> {
            let current = Link::load(s, id)?;
            ensure!(
                current.u1
                    && current.address == link.address
                    && current.base == link.base
                    && current.api_key == link.api_key,
                "U1 连接信息已变化，已取消启动。"
            );
            slice.preflight(&inspect(&link)?, &name)
        };
        check()?;
        slice.upload(&link, &name)?;
        check()?;
        after_upload(&link, &name, &slice)
    })();
    s.cloud.u1_sending.lock().unwrap().remove(&link.address);
    result
}

pub fn send_u1(s: &Shared, id: &str, path: &Path, nozzle: &str, job: &str) -> Result<String> {
    transfer(s, id, path, nozzle, job, start)
}

#[cfg(test)]
fn upload_u1(s: &Shared, id: &str, path: &Path, nozzle: &str, job: &str) -> Result<String> {
    transfer(s, id, path, nozzle, job, |_, name, _| Ok(name.to_owned()))
}

#[cfg(test)]
mod tests;
