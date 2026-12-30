use super::*;
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
};

fn status(white: f64) -> Value {
    json!({"result":{"status":{
        "led cavity_led":{"color_data":[[0.,0.,0.,white]]},
        "configfile":{"settings":{"led cavity_led":{"white_pin":"PA10"}}},
        "extruder":{"extruder_index":0},"extruder1":{"extruder_index":1},
        "extruder2":{"extruder_index":2},"extruder3":{"extruder_index":3},
        "machine_state_manager":{"main_state":0,"action_code":0},
        "webhooks":{"state":"ready"},"pause_resume":{"is_paused":false},
        "virtual_sdcard":{"is_active":false,"pl_env_valid":false},
        "print_stats":{"state":"complete","exception":null}
    }}})
}

fn respond(server: &TcpListener, url: &str, white: Option<f64>, response: Value) {
    let mut conn = server.accept().unwrap().0;
    conn.set_read_timeout(Some(TIMEOUT)).unwrap();
    let mut reader = BufReader::new(&conn);
    let method = if white.is_some() { "POST" } else { "GET" };
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), format!("{method} {url} HTTP/1.1"));
    let mut len = 0;
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line.trim().is_empty() {
            break;
        }
        if let Some(n) = line
            .trim()
            .to_ascii_lowercase()
            .strip_prefix("content-length: ")
        {
            len = n.parse().unwrap();
        }
    }
    if let Some(white) = white {
        let mut buf = vec![0; len];
        reader.read_exact(&mut buf).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&buf).unwrap(),
            json!({"led":"cavity_led","white":white})
        );
    }
    let body = response.to_string();
    write!(
        conn,
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
}

fn mock(initial: Value, readbacks: Option<(f64, f64)>) -> (Link, thread::JoinHandle<()>) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let link = Link::new(
        "moonraker",
        &server.local_addr().unwrap().to_string(),
        "",
        "Snapmaker U1",
    )
    .unwrap();
    let worker = thread::spawn(move || {
        respond(
            &server,
            "/server/info",
            None,
            json!({"result":{"klippy_connected":true,"klippy_state":"ready","components":["snapmakercloud"]}}),
        );
        respond(
            &server,
            &format!("{STATUS}&configfile=settings"),
            None,
            initial,
        );
        if let Some((after_on, after_off)) = readbacks {
            let ack = json!({"result":{"state":"success"}});
            respond(&server, "/printer/control/led", Some(1.), ack.clone());
            respond(&server, STATUS, None, status(after_on));
            if after_on == 1. {
                respond(&server, STATUS, None, status(1.));
            }
            respond(&server, "/printer/control/led", Some(0.), ack);
            respond(&server, STATUS, None, status(after_off));
        }
    });
    (link, worker)
}

#[test]
fn never_changes_existing_light_busy_or_nonstock_printer() {
    for (key, value) in [
        ("/led cavity_led/color_data", json!([[0, 0, 0, 0.25]])),
        ("/led cavity_led/color_data", json!([[0, 0, 0, null]])),
        ("/led cavity_led/color_data", json!([[1, 0, 0, 0]])),
        (
            "/configfile/settings/led cavity_led/white_pin",
            json!("PA11"),
        ),
        ("/extruder3/extruder_index", json!(0)),
        ("/print_stats/state", json!("printing")),
        ("/pause_resume/is_paused", json!(true)),
    ] {
        let mut initial = status(0.);
        *initial["result"]["status"].pointer_mut(key).unwrap() = value;
        let (link, worker) = mock(initial, None);
        let busy = Mutex::default();
        let error = illuminated(&link, &busy, || panic!("unexpected capture")).unwrap_err();
        assert!(
            error.to_string().contains("U1") && !error.to_string().contains("恢复关闭"),
            "{error}"
        );
        worker.join().unwrap();
        assert!(busy.lock().unwrap().is_empty());
    }
}

#[test]
fn no_capture_when_on_readback_fails() {
    let (link, worker) = mock(status(0.), Some((0., 0.)));
    let result = illuminated(&link, &Mutex::default(), || panic!("unexpected capture"));
    assert!(result.unwrap_err().to_string().contains("回读"));
    worker.join().unwrap();
}

#[test]
fn switches_back_and_verifies_after_capture_error() {
    let (link, worker) = mock(status(0.), Some((1., 0.)));
    let busy = Mutex::default();
    let result = illuminated(&link, &busy, || anyhow::bail!("mock capture error"));
    assert_eq!(result.unwrap_err().to_string(), "mock capture error");
    worker.join().unwrap();
    assert!(busy.lock().unwrap().is_empty());
}

#[test]
fn switches_back_and_verifies_after_capture() {
    let (link, worker) = mock(status(0.), Some((1., 0.)));
    let result = illuminated(&link, &Mutex::default(), || Ok(vec![1]));
    assert_eq!(result.unwrap(), vec![1]);
    worker.join().unwrap();
}

#[test]
fn reports_unconfirmed_restore_instead_of_accepting_image() {
    let (link, worker) = mock(status(0.), Some((1., 1.)));
    let busy = Mutex::default();
    let result = illuminated(&link, &busy, || Ok(vec![1]));
    assert!(result.unwrap_err().to_string().contains("恢复关闭"));
    worker.join().unwrap();
    assert!(busy.lock().unwrap().is_empty());
}
