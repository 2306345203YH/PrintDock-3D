use super::*;
use crate::printer::storage::Entry;

const NAME: &str = "PrintDock-0123456789abcdef0123456789abcdef.gcode";

#[test]
fn upload_streams_the_kx_form_with_both_lengths_and_requires_a_receipt() -> Result<()> {
    use std::io::{BufRead, BufReader, Seek, Write};
    use std::net::TcpListener;

    const SAMPLE: &str = "; KX\r\nG1 X1 Y1\n";
    const DELIMITER: &str = "------------------------a3a050b927d92a4c";
    for reply in [true, false] {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let url = format!(
            "http://{}/gcode_upload?s=privateToken",
            listener.local_addr()?
        );
        let server = std::thread::spawn(move || -> Result<()> {
            let (socket, _) = listener.accept()?;
            socket.set_read_timeout(Some(Duration::from_secs(5)))?;
            let mut stream = BufReader::new(socket);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                ensure!(stream.read_line(&mut headers)? > 0);
            }
            let expected = format!(
                "--{DELIMITER}\r\nContent-Disposition: form-data; name=\"filename\"\r\n\r\n{NAME}\r\n\
                 --{DELIMITER}\r\nContent-Disposition: form-data; name=\"gcode\"; filename=\"{NAME}\"\r\n\
                 Content-Type: application/octet-stream\r\n\r\n{SAMPLE}\r\n--{DELIMITER}--\r\n"
            );
            assert!(headers.starts_with("POST /gcode_upload?s=privateToken HTTP/1.1\r\n"));
            assert!(headers.contains(&format!("X-File-Length: {}\r\n", SAMPLE.len())));
            assert!(headers.contains(&format!("Content-Length: {}\r\n", expected.len())));
            assert!(headers.contains(&format!(
                "Content-Type: multipart/form-data; boundary={DELIMITER}\r\n"
            )));
            assert!(!headers.to_ascii_lowercase().contains("transfer-encoding"));
            let mut received = vec![0; expected.len()];
            stream.read_exact(&mut received)?;
            assert_eq!(received, expected.as_bytes());
            if reply {
                let body = json!({"code":200,"data":{"gcode":NAME}}).to_string();
                write!(
                    stream.get_mut(),
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )?;
            }
            Ok(())
        });
        let mut file = tempfile::tempfile()?;
        file.write_all(SAMPLE.as_bytes())?;
        file.rewind()?;
        let result = upload(url, NAME, file, SAMPLE.len() as u64);
        server.join().unwrap()?;
        if reply {
            result?;
        } else {
            let error = result.unwrap_err().to_string();
            assert!(error.ends_with("未启动打印"));
            assert!(!error.contains("privateToken"));
        }
    }
    Ok(())
}

fn hub() -> Value {
    json!({"head_tools_model":1,"multi_color_box":[{
        "id":-1,"model_id":40002,"status":1,"loaded_slot":-1,
        "feed_status":{"code":200,"current_status":-1},
        "slots":[
            {"index":2,"status":5,"type":"PLA","edit_status":1,"color":[255,0,128]},
            {"index":1,"status":4,"type":"PLA","edit_status":2,"color":[255,255,255]},
            {"index":0,"status":5,"type":"PETG","edit_status":1,"color":[0,128,255]},
            {"index":3,"status":8,"type":"PLA","edit_status":0,"color":[255,255,255]}
        ]
    }]})
}

#[test]
fn reads_only_loaded_slots_and_refuses_topology_or_feed_changes() -> Result<()> {
    let mut data = hub();
    let slots = channels(&data)?;
    assert_eq!(slots.len(), 2);
    assert_eq!(slots[0]["index"], 2);
    assert_eq!(slots[0]["color"], "#FF0080");
    data["multi_color_box"][0]["feed_status"]["current_status"] = json!(3);
    assert!(channels(&data).is_err());
    let mut ace = hub();
    ace["multi_color_box"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":0}));
    assert!(channels(&ace).is_err());
    Ok(())
}

#[test]
fn matches_sliced_order_to_physical_channels_and_checks_changed_colors() -> Result<()> {
    let tools = vec![
        Filament {
            id: 7,
            material: "PLA".into(),
            color: "#ABDF01".into(),
        },
        Filament {
            id: 9,
            material: "PETG".into(),
            color: "#FFFFFF".into(),
        },
    ];
    let mut selected = vec![
        Selection {
            id: 2,
            index: 0,
            color: "#0080FF".into(),
        },
        Selection {
            id: 1,
            index: 2,
            color: "#FF0080".into(),
        },
    ];
    let slots = channels(&hub())?;
    let result = mapping(&tools, &selected, &slots)?;
    assert_eq!(
        result[0],
        json!({"paint_index":0,"ams_index":2,"material_type":"PLA",
        "paint_color":[171,223,1,255],"ams_color":[255,0,128,255]})
    );
    assert_eq!(result[1]["ams_index"], 0);
    let body = start_data(
        NAME,
        99,
        result,
        &json!({"features":{"auto_leveling_support":true}}),
    );
    assert_eq!(body["filename"], NAME);
    assert_eq!(body["filepath"], "/");
    assert_eq!(body["url"], "");
    assert_eq!(body["filesize"], 99);
    assert_eq!(body["ams_settings"]["use_ams"], true);
    assert_eq!(body["task_settings"]["auto_leveling"], 1);
    selected[0].color = "#0080FA".into();
    assert!(validate(&tools, &selected, &slots).is_err());
    selected[0].color = "#FF0080".into();
    selected[0].index = 2;
    assert!(validate(&tools, &selected, &slots).is_err());
    selected[0].id = 1;
    assert!(validate(&tools, &selected, &slots).is_err());
    Ok(())
}

#[test]
fn rejects_busy_printer_nozzle_mismatch_and_foreign_upload_urls() -> Result<()> {
    let host = "192.168.10.28".parse::<Ipv4Addr>()?;
    let mut info = json!({"model":"Anycubic Kobra X","ip":host,"state":"free","project":null,
        "urls":{"fileUploadurl":"http://192.168.10.28:18910/gcode_upload?s=sampleToken"}});
    check_info(host, &info)?;
    upload_url(host, &info)?;
    for forged in [
        "http://192.168.10.27:18910/gcode_upload?s=sampleToken",
        "http://192.168.10.28:18910/gcode_upload?s=sampleToken&test=1",
        "http://192.168.10.28:18910/gcode_upload?s=sampleToken#url",
        "http://192.168.10.28:18910/gcode_upload?s=sampleToken/other",
    ] {
        info["urls"]["fileUploadurl"] = json!(forged);
        assert!(upload_url(host, &info).is_err());
    }
    info["project"] = json!({"state":"printing"});
    assert!(check_info(host, &info).is_err());
    info["project"] = Value::Null;
    info["nozzle_diameter"] = json!("0.6");
    assert!(check_info(host, &info).is_err());
    Ok(())
}

#[test]
fn ack_and_inventory_must_name_the_same_complete_upload() -> Result<()> {
    let item = Entry {
        path: NAME.into(),
        size: 1234,
        modified: None,
    };
    receipt(&json!({"code":200,"data":{"gcode":NAME}}), NAME)?;
    stored(std::slice::from_ref(&item), NAME, 1234)?;
    assert!(receipt(&json!({"code":200,"data":{"gcode":"other.gcode"}}), NAME).is_err());
    assert!(receipt(&json!({"code":19001,"data":{"gcode":NAME}}), NAME).is_err());
    assert!(stored(std::slice::from_ref(&item), NAME, 1235).is_err());
    assert!(stored(&[item.clone(), item], NAME, 1234).is_err());
    Ok(())
}

#[test]
fn delivery_alone_is_not_acceptance_and_immediate_failure_stops_confirmation() -> Result<()> {
    let mut state = Started::default();
    let report = json!({"action":"start","code":200,"state":"printing","data":{"filename":NAME}});
    state.observe("response", &json!({"msgid":"other","code":0}), "id", NAME)?;
    state.observe("print/report", &report, "id", NAME)?;
    assert!(state.matched.is_none());
    state.observe("response", &json!({"msgid":"id","code":0}), "id", NAME)?;
    assert!(state.matched.is_none());
    state.observe("print/report", &report, "id", NAME)?;
    assert!(!state.confirmed(Instant::now()));
    assert!(state.confirmed(Instant::now() + Duration::from_secs(6)));
    let ended = json!({"action":"stop","code":10111,"state":"stoped","data":{"filename":NAME}});
    assert!(state.observe("print/report", &ended, "id", NAME).is_err());
    let resumed_idle = json!({"action":"report","code":200,"data":{"state":"free"}});
    assert!(
        state
            .observe("info/report", &resumed_idle, "id", NAME)
            .unwrap_err()
            .is::<StartUnknown>()
    );
    Ok(())
}
