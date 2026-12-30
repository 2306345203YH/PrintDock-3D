use super::*;
use std::io::Write;
use zip::{ZipWriter, write::SimpleFileOptions};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
const PROJECT: &str = r#"<config>
  <object id="1"/><object id="4"><metadata key="name" value="组件"/>
    <part id="2" subtype="normal_part"><metadata key="extruder" value="2"/>
      <metadata key="name" value="底座"/></part><part id="3" subtype="normal_part">
      <metadata key="name" value="盖子"/></part></object>
  <plate><metadata key="plater_id" value="1"/><model_instance>
    <metadata key="object_id" value="1"/><metadata key="instance_id" value="0"/></model_instance></plate>
  <plate><metadata key="plater_id" value="2"/><metadata key="gcode_file" value="stale"/>
    <model_instance><metadata key="object_id" value="4"/><metadata key="instance_id" value="0"/>
      <metadata key="identify_id" value="17"/></model_instance></plate></config>"#;
const ROOT: &str = r#"<model xmlns:p="http://schemas.microsoft.com/3dmanufacturing/production/2015/06">
  <resources><object id="1"/><object id="4"><components>
    <component objectid="2" p:path="/3D/Objects/c.model" transform="1 0 0 0 1 0 0 0 1 3 4 5"/>
    <component objectid="3" p:path="/3D/Objects/c.model"/></components></object></resources>
  <build><item objectid="1"/><item objectid="4" transform="1 0 0 0 1 0 0 0 1 407.2 80 1"/></build></model>"#;

fn archive(path: &Path, entries: &[(&str, &[u8])]) -> Result<()> {
    let mut z = ZipWriter::new(File::create(path)?);
    for (name, data) in entries {
        z.start_file(*name, SimpleFileOptions::default())?;
        z.write_all(data)?;
    }
    z.finish()?;
    Ok(())
}

fn pick(id: &str, copies: usize) -> Pick {
    Pick {
        id: id.into(),
        copies,
    }
}

fn fixture(path: &Path) -> Result<()> {
    fixture_model(path, PROJECT, ROOT)
}

fn fixture_model(path: &Path, project: &str, root: &str) -> Result<()> {
    let cfg = json!({"printer_model":"Bambu Lab A1", "nozzle_diameter":["0.4"],
        "filament_type":["PLA","PETG"],"nozzle_temperature":["210","215","245","250"],
        "nozzle_temperature_range_low":["190"], "nozzle_temperature_range_high":["230"],
        "filament_flow_ratio":["0.98","0.99"],"filament_max_volumetric_speed":["20","21"],
        "printable_area":["0x0","256x0","256x256","0x256"], "wall_loops":"3", "layer_height":"0.2",
        "sparse_infill_density":"17%", "wipe_tower_x":["10","25"],"different_settings_to_system":["","",""]});
    archive(
        path,
        &[
            (TYPES, b"<Types/>"),
            (CONFIG, cfg.to_string().as_bytes()),
            (OBJECTS, project.as_bytes()),
            (MODEL, root.as_bytes()),
            ("3D/Objects/c.model", b"<model/>"),
            (
                "_rels/.rels",
                br#"<Relationships><Relationship Target="/3D/3dmodel.model"/></Relationships>"#,
            ),
            (
                "3D/_rels/3dmodel.model.rels",
                br#"<Relationships><Relationship Target="/3D/Objects/c.model"/></Relationships>"#,
            ),
            ("Metadata/plate_2.gcode", b"stale"),
            ("Metadata/plate_2.png", PNG),
            (
                "Metadata/layer_heights_profile.txt",
                b"object_id=1|discard\nobject_id=2|retain\n",
            ),
            (
                "Metadata/layer_config_ranges.xml",
                br#"<root><object id="1"/><object id="2" value="keep"/></root>"#,
            ),
        ],
    )
}

#[test]
fn stored_plates_keep_real_numbers_and_reject_unsafe_mappings() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let file = temp.path().join("multi.gcode.3mf");
    let plate = |n, outside| {
        format!(
            r##"<plate><metadata key="index" value="{n}"/><metadata key="outside" value="{outside}"/>
        <object skipped="false"/><filament id="2" type="PETG" color="#ffffff"/></plate>"##
        )
    };
    let write = |last, material| {
        let metadata = format!(
            "<config>{}{}{}</config>",
            plate(5, true),
            plate(2, false),
            plate(last, false)
        );
        let settings = json!({"printer_model":"Bambu Lab A1","nozzle_diameter":["0.4"],"filament_type":["PLA",material]});
        archive(
            &file,
            &[
                (TYPES, b"<Types/>"),
                (CONFIG, settings.to_string().as_bytes()),
                (MODEL, ROOT.as_bytes()),
                ("Metadata/slice_info.config", metadata.as_bytes()),
                ("Metadata/plate_5.gcode", b"G1 X20"),
                ("Metadata/plate_2.gcode", b"G1 X10"),
            ],
        )
    };
    write(7, "PETG")?;
    let plates = stored_plates(&file)?;
    assert_eq!(
        plates.iter().map(|p| p.number).collect::<Vec<_>>(),
        vec![2, 5]
    );
    assert_eq!(plates[0].tools[0].id, 2);
    assert!(plates[0].reason.is_none());
    assert!(plates[1].reason.is_some());
    write(2, "PETG")?;
    assert!(stored_plates(&file).is_err());
    write(7, "PLA")?;
    assert!(stored_plates(&file).is_err());
    Ok(())
}

#[test]
fn extracts_part_preserves_transform_reindexes_layers_and_removes_stale_gcode() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let source = temp.path().join("source.3mf");
    let target = temp.path().join("dest.3mf");
    fixture(&source)?;
    let before = fs::read(&source)?;
    let info = inspect(&source)?;
    assert_eq!(info["plates"][1]["objects"][0]["parts"][1]["id"], "4:3");
    assert_eq!(thumbnail(&source, 2)?, PNG);
    assert!(thumbnail(&source, 1).is_err());
    let mut src = open(&source)?;
    let mut cfg = config(&mut src)?;
    edit::apply_settings(
        &mut cfg,
        &json!({"sparse_infill_density":0,"nozzle_temperature":216}),
    )?;
    assert_eq!(
        edit::prepare(&mut src, &target, 2, &[pick("4:3", 3)], &mut cfg)?,
        3
    );
    assert_eq!(fs::read(source)?, before);
    let mut output = open(&target)?;
    let info = inspect(&target)?;
    assert_eq!(info["plates"].as_array().unwrap().len(), 1);
    assert_eq!(info["plates"][0]["objects"][0]["name"], "盖子");
    assert_eq!(info["plates"][0]["objects"][0]["count"], 3);
    assert!(output.index_for_name("Metadata/plate_2.gcode").is_none());
    let cfg = config(&mut output)?;
    assert_eq!(cfg["sparse_infill_density"], "0%");
    assert_eq!(
        cfg["nozzle_temperature"],
        json!(["216", "216", "245", "250"])
    );
    assert_eq!(cfg["wipe_tower_x"], json!(["25"]));
    assert_eq!(
        cfg["different_settings_to_system"],
        json!(["sparse_infill_density", "nozzle_temperature", ""])
    );
    let model = xml(&mut output, MODEL)?;
    let items: Vec<_> = model.get_child("build").unwrap().tags("item").collect();
    assert_eq!(items.len(), 3);
    assert_eq!(
        items
            .iter()
            .map(|i| i.attr("p:UUID").unwrap())
            .collect::<HashSet<_>>()
            .len(),
        3
    );
    let x = items[0]
        .attr("transform")?
        .split_whitespace()
        .nth(9)
        .unwrap()
        .parse::<f64>()?;
    assert!((x - 100.0).abs() < 1e-6);
    let parts = model
        .get_child("resources")
        .unwrap()
        .get_child("object")
        .unwrap()
        .get_child("components")
        .unwrap();
    assert_eq!(parts.tags("component").count(), 1);
    let part = parts.get_child("component").unwrap();
    assert_eq!(part.attr("objectid")?, "3");
    assert_eq!(part.attr("p:path")?, "/3D/Objects/c.model");
    assert_eq!(
        small(&mut output, "Metadata/layer_heights_profile.txt")?,
        b"object_id=1|retain\n"
    );
    let ranges = xml(&mut output, "Metadata/layer_config_ranges.xml")?;
    assert_eq!(ranges.tags("object").count(), 1);
    assert_eq!(ranges.get_child("object").unwrap().attr("id")?, "1");
    assert_eq!(ranges.get_child("object").unwrap().attr("value")?, "keep");
    Ok(())
}

#[test]
fn independent_quantities_for_parts_of_the_same_assembly() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let source = temp.path().join("source.3mf");
    let target = temp.path().join("parts.3mf");
    fixture(&source)?;
    let mut src = open(&source)?;
    let mut cfg = config(&mut src)?;
    assert_eq!(
        edit::prepare(
            &mut src,
            &target,
            2,
            &[pick("4:2", 3), pick("4:3", 2)],
            &mut cfg
        )?,
        5
    );
    let mut output = open(&target)?;
    let info = inspect(&target)?;
    let objects = info["plates"][0]["objects"].as_array().unwrap();
    assert_eq!(objects.len(), 2);
    assert_eq!(objects[0]["name"], "底座");
    assert_eq!(objects[0]["count"], 3);
    assert_eq!(objects[1]["name"], "盖子");
    assert_eq!(objects[1]["count"], 2);
    let model = xml(&mut output, MODEL)?;
    let resources = model.get_child("resources").unwrap();
    assert_eq!(resources.tags("object").count(), 2);
    let object = resources.get_child("object").unwrap();
    let components = object.get_child("components").unwrap();
    assert_eq!(components.tags("component").count(), 1);
    let component = components.get_child("component").unwrap();
    assert_eq!(component.attr("objectid")?, "2");
    assert_eq!(component.attr("transform")?, "1 0 0 0 1 0 0 0 1 3 4 5");
    let settings = xml(&mut output, OBJECTS)?;
    assert_eq!(
        settings.get_child("object").unwrap().meta("extruder"),
        Some("2")
    );
    let plate = settings.get_child("plate").unwrap();
    assert_eq!(
        plate
            .tags("model_instance")
            .map(|e| e.meta("identify_id").unwrap())
            .collect::<HashSet<_>>()
            .len(),
        5
    );
    assert_eq!(
        plate
            .tags("model_instance")
            .map(|e| e.meta("instance_id").unwrap())
            .collect::<Vec<_>>(),
        ["0", "1", "2", "0", "1"]
    );
    let layers = xml(&mut output, "Metadata/layer_config_ranges.xml")?;
    assert_eq!(
        layers
            .tags("object")
            .map(|e| e.attr("id").unwrap())
            .collect::<Vec<_>>(),
        ["1", "2"]
    );
    assert_eq!(
        small(&mut output, "Metadata/layer_heights_profile.txt")?,
        b"object_id=1|retain\nobject_id=2|retain\n"
    );

    // Selecting from the newly generated plate must not multiply its existing counts.
    let next = temp.path().join("objects.3mf");
    let picks = [
        pick(objects[0]["id"].as_str().unwrap(), 1),
        pick(objects[1]["id"].as_str().unwrap(), 4),
    ];
    assert_eq!(edit::prepare(&mut output, &next, 1, &picks, &mut cfg)?, 5);
    let new_info = inspect(&next)?;
    assert_eq!(new_info["plates"][0]["objects"][0]["count"], 1);
    assert_eq!(new_info["plates"][0]["objects"][1]["count"], 4);
    Ok(())
}

#[test]
fn mixed_parts_and_whole_objects_reindex_settings_by_first_build_instance() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let source = temp.path().join("source.3mf");
    let target = temp.path().join("mixed.3mf");
    let project = PROJECT.replace(
        "</plate></config>",
        r#"<model_instance><metadata key="object_id" value="1"/>
        <metadata key="instance_id" value="1"/></model_instance></plate></config>"#,
    );
    let model = ROOT.replace(
        "</build>",
        r#"<item objectid="1" transform="1 0 0 0 1 0 0 0 1 312.2 0 0"/></build>"#,
    );
    fixture_model(&source, &project, &model)?;
    let mut src = open(&source)?;
    let mut cfg = config(&mut src)?;
    assert_eq!(
        edit::prepare(
            &mut src,
            &target,
            2,
            &[pick("1", 2), pick("4:3", 3)],
            &mut cfg
        )?,
        5
    );
    let mut output = open(&target)?;
    let model = xml(&mut output, MODEL)?;
    let items = model
        .get_child("build")
        .unwrap()
        .tags("item")
        .collect::<Vec<_>>();
    assert_eq!(items.len(), 5);
    assert_eq!(items[3].attr("objectid")?, "1");
    assert_eq!(items[3].attr("transform")?, "1 0 0 0 1 0 0 0 1 5 0 0");
    let ranges = xml(&mut output, "Metadata/layer_config_ranges.xml")?;
    let mut mapped = ranges.tags("object");
    let first = mapped.next().unwrap();
    let second = mapped.next().unwrap();
    assert_eq!(first.attr("id")?, "2");
    assert!(!first.attributes.contains_key("value"));
    assert_eq!(second.attr("id")?, "1");
    assert_eq!(second.attr("value")?, "keep");
    assert!(mapped.next().is_none());
    assert_eq!(
        small(&mut output, "Metadata/layer_heights_profile.txt")?,
        b"object_id=2|discard\nobject_id=1|retain\n"
    );
    Ok(())
}

#[test]
fn invalid_archives_and_scripts_are_rejected() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("invalid.3mf");
    fs::write(&path, b"not zip")?;
    assert!(inspect(&path).is_err());
    for (name, data) in [
        ("../escaped", "x"),
        ("3d/3dmodel.model", "x"),
        (CONFIG, r#"{"post_process":["do not execute"]}"#),
    ] {
        archive(
            &path,
            &[
                (MODEL, b"<model/>"),
                (TYPES, b"<Types/>"),
                (name, data.as_bytes()),
            ],
        )?;
        assert!(inspect(&path).is_err());
    }
    archive(
        &path,
        &[
            (MODEL, b"<model/>"),
            (TYPES, b"<Types/>"),
            (CONFIG, b"{}"),
            (OBJECTS, b"<!DOCTYPE config><config/>"),
        ],
    )?;
    assert!(inspect(&path).is_err());
    archive(&path, &[(MODEL, b"<model/>"), (TYPES, b"<Types/>")])?;
    assert_eq!(inspect(&path)?["editable"], false);
    Ok(())
}

#[test]
fn settings_and_selection_checked_before_studio() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let source = temp.path().join("source.3mf");
    fixture(&source)?;
    for invalid in [
        json!({}),
        json!({"nozzle_temperature":null}),
        json!({"nozzle_temperature":350}),
        json!({"wall_loops":1.5}),
        json!({"wall_loops":0}),
        json!({"layer_height":"0.2"}),
        json!({"start_gcode":1}),
    ] {
        assert!(validate_settings(&invalid).is_err());
    }
    let mut z = open(&source)?;
    let mut cfg = config(&mut z)?;
    assert!(edit::apply_settings(&mut cfg, &json!({"nozzle_temperature":245})).is_err());
    for (plate, selections) in [
        (0, vec![]),
        (3, vec![]),
        (2, vec![pick("1", 1)]),
        (2, vec![pick("4:5", 1)]),
        (2, vec![pick("4", 0)]),
        (2, vec![pick("4", 51)]),
        (2, vec![pick("4:2", 21), pick("4:3", 30)]),
        (2, vec![pick("4:2", 1), pick("4:2", 1)]),
        (2, vec![pick("4", 1), pick("4:3", 1)]),
        (2, vec![pick("4:2", 1), pick("1", 1)]),
    ] {
        assert!(
            build(
                &source,
                temp.path(),
                Path::new("unused"),
                plate,
                &selections,
                &json!({}),
                true
            )
            .is_err()
        );
        assert!(!temp.path().join("input.3mf").exists());
    }
    Ok(())
}

#[test]
fn verifies_slice_count_and_studio_warnings_before_allowing_print() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("result.3mf");
    let details = br##"<config><plate>
        <metadata key="index" value="1"/><metadata key="outside" value="false"/>
        <metadata key="prediction" value="51"/><metadata key="weight" value="0.5"/>
        <object skipped="false"/><filament id="1" type="PLA" color="#F4A925"/>
        <filament id="3" type="PLA" color="#000000"/></plate></config>"##;
    archive(
        &path,
        &[
            (TYPES, b"<Types/>"),
            (MODEL, b"<model/>"),
            ("Metadata/plate_1.gcode", b"; sample"),
            ("Metadata/slice_info.config", details),
        ],
    )?;
    let info = json!({"nozzle":"0.4","warning":""});
    let report = json!({"sliced_plates":[{"warning_message":""}]});
    assert_eq!(slice_stats(&path, 1, &info, &report)?["printable"], true);
    assert_eq!(slice_stats(&path, 1, &info, &report)?["tools"][1]["id"], 3);
    assert!(slice_stats(&path, 2, &info, &report).is_err());
    assert!(slice_stats(&path, 1, &info, &json!({})).is_err());
    let report = json!({"sliced_plates":[{"warning_message":"check"}]});
    let stats = slice_stats(&path, 1, &info, &report)?;
    assert_eq!(stats["printable"], false);
    assert_eq!(stats["warning"], "check");
    Ok(())
}

#[test]
#[ignore = "设置 PRINTDOCK_TEST_3MF 和 BAMBU_STUDIO_ROOT，使用可信工程和已安装的 Studio 执行本地切片"]
fn installed_studio_round_trip() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let source = std::env::var("PRINTDOCK_TEST_3MF")?;
    let studio = std::env::var("BAMBU_STUDIO_ROOT")?;
    let info = inspect(Path::new(&source))?;
    let p = info["plates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["objects"][0]["id"].is_string())
        .context("缺少对象")?;
    let (info, stats) = build(
        Path::new(&source),
        temp.path(),
        &Path::new(&studio).join("bambu-studio.exe"),
        p["number"].as_u64().unwrap() as usize,
        &[pick(p["objects"][0]["id"].as_str().unwrap(), 1)],
        &json!({}),
        true,
    )?;
    assert_eq!(info["plates"].as_array().unwrap().len(), 1);
    assert_eq!(info["plates"][0]["objects"][0]["count"], 1);
    assert!(stats["seconds"].as_u64().unwrap() > 0);
    Ok(())
}
