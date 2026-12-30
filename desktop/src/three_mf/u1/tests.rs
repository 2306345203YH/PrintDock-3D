use super::*;

fn project() -> Result<(Element, Value)> {
    let model = br#"<config><object id="301"><metadata key="extruder" value="1"/>
        <part id="300"><metadata key="extruder" value="3"/></part><part id="299"/>
        </object><plate><metadata key="filament_maps" value="1 1 1"/></plate></config>"#;
    let cfg = json!({"filament_type":["PLA","TPU","PETG"],"filament_colour":["#F4A925","#123456","#000000"]});
    Ok((Element::parse(model.as_slice())?, cfg))
}

#[test]
fn positions_follow_the_slicers_rotations_and_reject_changed_geometry() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let write = |folder: &str, offsets: [f32; 2], mismatch: f32| -> Result<()> {
        let root = dir.path().join(folder);
        fs::create_dir_all(&root)?;
        let mut out = File::create(root.join("obj_1_pd6.stl"))?;
        out.write_all(&[0; 80])?;
        out.write_all(&2u32.to_le_bytes())?;
        for x in offsets {
            out.write_all(&[0; 12])?;
            let triangle = if folder == "reference" {
                [x, 2., 1., x + 1., 2., 1., x, 3., 1.]
            } else {
                [x, 8., 0., x, 9., 0., x - 1., 8. + mismatch, 0.]
            };
            for value in triangle {
                out.write_all(&value.to_le_bytes())?;
            }
            out.write_all(&[0; 2])?;
        }
        Ok(())
    };
    let model = Element::parse(
        br#"<model><build>
        <item objectid="6" transform="1 0 0 0 1 0 0 0 1 1 2 1"/>
        <item objectid="6" transform="1 0 0 0 1 0 0 0 1 1 2 1"/>
        </build></model>"#
            .as_slice(),
    )?;
    write("reference", [1., 1.], 0.)?;
    write("arranged", [5., 9.], 0.)?;
    let result = placement::placed(dir.path(), model.clone())?;
    for (item, x) in result
        .get_child("build")
        .unwrap()
        .tags("item")
        .zip([5., 9.])
    {
        let t = item
            .attr("transform")?
            .split_whitespace()
            .map(str::parse::<f64>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        assert_eq!(t, [0., 1., 0., -1., 0., 0., 0., 0., 1., x, 8., 0.]);
    }
    write("arranged", [5., 9.], 0.1)?;
    assert!(placement::placed(dir.path(), model).is_err());
    Ok(())
}

#[test]
fn remaps_sparse_material_ids_and_inherited_parts() -> Result<()> {
    let (mut root, cfg) = project()?;
    let tools = assign(&mut root, &cfg, Some(&[2, 0]))?;
    assert_eq!(
        json!(tools),
        json!([
        {"id":1,"tool":2,"color":"#F4A925","material":"PLA"},
        {"id":3,"tool":0,"color":"#000000","material":"PETG"}])
    );
    let object = root.get_child("object").unwrap();
    assert_eq!(object.meta("extruder"), Some("3"));
    assert_eq!(
        object
            .tags("part")
            .map(|e| e.meta("extruder"))
            .collect::<Vec<_>>(),
        [Some("1"), Some("3")]
    );
    assert_eq!(root.get_child("plate").unwrap().meta("filament_maps"), None);
    Ok(())
}

#[test]
fn rejects_incomplete_or_repeated_maps_and_local_scripts() -> Result<()> {
    let (mut root, cfg) = project()?;
    for bad in [&[1][..], &[2, 2], &[1, 4]] {
        assert!(assign(&mut root, &cfg, Some(bad)).is_err());
    }
    let data =
        br#"<config><object><metadata key="post_process" value="blocked"/></object></config>"#;
    assert!(check_overrides(&Element::parse(data.as_slice())?).is_err());
    assert_eq!(seconds("1d 1h 3m 9s")?, 90189);
    assert!(seconds("invalid").is_err());
    Ok(())
}

#[test]
fn validates_output_plate_temperatures_and_first_layer() -> Result<()> {
    assert!(bed_temperature_key("Smooth PEI Plate").is_err());
    let tools = [Tool {
        id: 1,
        material: "PLA".into(),
        color: "#112233".into(),
        tool: 0,
    }];
    let mut cfg = json!({"curr_bed_type":"Textured PEI Plate","initial_layer_print_height":"0.25",
        "textured_plate_temp_initial_layer":["65","65","65","65"]});
    let work = tempfile::tempdir()?;
    let path = work.path().join("fixture.gcode");
    let gcode = "PRINT_START\nT0\nM190 S65\nEXCLUDE_OBJECT_START NAME=object\nPRINT_END\n\
        ; printer_model = Snapmaker U1\n; gcode_flavor = klipper\n; nozzle_diameter = 0.4,0.4,0.4,0.4\n\
        ; curr_bed_type = Textured PEI Plate\n; first_layer_bed_temperature = 65\n; first_layer_height = 0.250\n\
        ; textured_plate_temp_initial_layer = 65,65,65,65\n; filament used [mm] = 3,0,0,0\n\
        ; filament used [g] = 1,0,0,0\n; estimated printing time (normal mode) = 20s\n\
        ; filament_colour = #112233\n; filament_type = PLA\n; CONFIG_BLOCK_END\n";
    fs::write(&path, gcode)?;
    let stats = check(&path, &tools, 1, &cfg)?;
    assert_eq!(stats["first_layer_bed_temp"].as_f64(), Some(65.));
    assert_eq!(stats["first_layer_height"].as_f64(), Some(0.25));
    for (from, to) in [
        ("Textured PEI Plate", "High Temp Plate"),
        ("M190 S65", "M190 S80"),
        ("0.250", "0.200"),
    ] {
        fs::write(&path, gcode.replace(from, to))?;
        assert!(check(&path, &tools, 1, &cfg).is_err());
    }
    fs::write(&path, gcode)?;
    cfg["textured_plate_temp_initial_layer"][0] = json!("45");
    assert!(check(&path, &tools, 1, &cfg).is_err());
    Ok(())
}

#[test]
#[ignore = "设置 PRINTDOCK_TEST_U1_3MF 指向可信的第 2 盘使用两种耗材的工程，在本机实际切片"]
fn installed_orca_roundtrip() -> Result<()> {
    let source = env::var("PRINTDOCK_TEST_U1_3MF")?;
    let work = tempfile::tempdir()?;
    let orca = executable().context("本机没有 Snapmaker Orca。")?;
    let (info, stats) = build(
        Path::new(&source),
        work.path(),
        &orca,
        2,
        &[],
        &json!({}),
        Target::U1 {
            tool_map: Some(&[2, 0]),
            bed_type: None,
        },
    )?;
    assert_eq!(info["machine"], "Snapmaker U1");
    assert_eq!(stats["tools"][0]["tool"], 2);
    assert_eq!(stats["tools"][1]["tool"], 0);
    assert_eq!(stats["bed_type"], "Textured PEI Plate");
    assert!(
        stats["first_layer_bed_temp"]
            .as_f64()
            .is_some_and(|t| t > 0.)
    );
    assert!(stats["first_layer_height"].as_f64().is_some_and(|h| h > 0.));
    let mut output = open(&work.path().join("result.3mf"))?;
    let gcode = output.by_name("Metadata/plate_1.gcode")?;
    assert!(gcode.size() > 0);
    Ok(())
}
