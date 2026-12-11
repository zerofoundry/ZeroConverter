//! Runs the real binary, the way scripts and other tools will.
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};

fn zeroconverter(args: &[&str], dir: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_zeroconverter"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run zeroconverter")
}

/// Every stdout line is a JSON object.
fn lines(out: &Output) -> Vec<Value> {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("not JSON: {l} ({e})")))
        .collect()
}

fn png(path: &Path) {
    image::RgbaImage::from_pixel(8, 8, image::Rgba([200, 40, 40, 255]))
        .save(path)
        .unwrap();
}

#[test]
fn version_is_json_with_the_interface_version() {
    let dir = tempfile::tempdir().unwrap();
    let out = zeroconverter(&["version", "--json"], dir.path());
    assert_eq!(out.status.code(), Some(0));
    let v = &lines(&out)[0];
    assert_eq!(v["tool"], "zeroconverter");
    assert_eq!(v["interface"], "0");
    assert_eq!(v["job_schema"], "zeroconverter.job/v0");
    assert_eq!(v["standard"], "zero-app/v0");
    assert!(!v["build"].as_str().unwrap().is_empty());
}

#[test]
fn capabilities_list_formats_and_routes() {
    let dir = tempfile::tempdir().unwrap();
    let out = zeroconverter(&["capabilities", "--json"], dir.path());
    assert_eq!(out.status.code(), Some(0));
    let caps = &lines(&out)[0];
    let image = caps["families"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["family"] == "image")
        .unwrap();
    assert!(image["formats"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["id"] == "webp" && f["write"] == true));
    assert!(image["options"]
        .as_array()
        .unwrap()
        .iter()
        .any(|o| o["key"] == "resize_mode"));
    // Each writable format carries the full specs it honours; quality is
    // offered where the encoder uses it, not on PNG.
    let format = |id: &str| {
        image["formats"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(format("jpg")["options"][0]["key"], "quality");
    assert_eq!(format("jpg")["options"][0]["default"], 90);
    assert!(format("png")["options"]
        .as_array()
        .unwrap()
        .iter()
        .all(|o| o["key"] != "quality"));
    assert_eq!(caps["job_schemas"][0], "zeroconverter.job/v0");
    assert_eq!(caps["effects"]["network"], "none");
}

#[test]
fn run_converts_and_reports_size_and_hash() {
    let dir = tempfile::tempdir().unwrap();
    png(&dir.path().join("red.png"));
    std::fs::write(
        dir.path().join("job.json"),
        r#"{"schema":"zeroconverter.job/v0","inputs":["red.png"],"format":"webp"}"#,
    )
    .unwrap();
    let out = zeroconverter(&["run", "--job", "job.json"], dir.path());
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let all = lines(&out);
    assert_eq!(all[0]["event"], "job_started");
    assert_eq!(all[0]["schema"], "zeroconverter.event/v0");
    assert_eq!(all[0]["items"], 1);
    let result = all.last().unwrap();
    assert_eq!(result["event"], "result");
    assert_eq!(result["summary"]["ok"], 1);
    let item = &result["items"][0];
    assert_eq!(item["status"], "ok");
    assert_eq!(item["output"]["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(item["output"]["rel_path"], "red.webp");
    assert!(dir.path().join("red.webp").exists());

    // Same input, same options, same version: same bytes.
    std::fs::remove_file(dir.path().join("red.webp")).unwrap();
    let again = lines(&zeroconverter(&["run", "--job", "job.json"], dir.path()));
    assert_eq!(
        again.last().unwrap()["items"][0]["output"]["sha256"],
        item["output"]["sha256"]
    );
}

#[test]
fn a_missing_input_fails_that_item_with_a_code() {
    let dir = tempfile::tempdir().unwrap();
    png(&dir.path().join("red.png"));
    std::fs::write(
        dir.path().join("job.json"),
        r#"{"schema":"zeroconverter.job/v0","inputs":["red.png","nope.png"],"format":"bmp"}"#,
    )
    .unwrap();
    let out = zeroconverter(&["run", "--job", "job.json"], dir.path());
    assert_eq!(out.status.code(), Some(1));
    let result = lines(&out).pop().unwrap();
    assert_eq!(result["summary"]["ok"], 1);
    assert_eq!(result["items"][1]["status"], "failed");
    assert_eq!(result["items"][1]["error"]["code"], "io");
    assert_eq!(result["items"][1]["retryable"], "unknown");
}

/// Which outputs start FFmpeg: every video target, and audio written as M4A
/// or AAC. `families` keeps saying `video` (not all audio needs FFmpeg);
/// `also_for` names the audio outputs that do.
#[test]
fn capabilities_say_which_outputs_start_ffmpeg() {
    let dir = tempfile::tempdir().unwrap();
    let caps = &lines(&zeroconverter(&["capabilities", "--json"], dir.path()))[0];
    let family = |name: &str| {
        caps["families"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["family"] == name)
            .unwrap()
            .clone()
    };
    let needs = |name: &str, id: &str| {
        family(name)["formats"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["id"] == id)
            .unwrap()["needs_ffmpeg"]
            .clone()
    };
    assert_eq!(needs("audio", "m4a"), true);
    assert_eq!(needs("audio", "aac"), true);
    assert_eq!(needs("audio", "flac"), false);
    assert_eq!(needs("image", "png"), false);
    assert_eq!(needs("video", "mkv"), true);

    let image_needing: Vec<Value> = family("image")["formats"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["needs_ffmpeg"] == true)
        .map(|f| f["id"].clone())
        .collect();
    let audio_needing: Vec<Value> = family("audio")["formats"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["needs_ffmpeg"] == true)
        .map(|f| f["id"].clone())
        .collect();
    let processes = caps["effects"]["child_processes"].as_array().unwrap();
    assert_eq!(processes.len(), 2);
    for entry in processes {
        assert_eq!(entry["families"], serde_json::json!(["video"]));
        assert_eq!(
            entry["also_for"],
            serde_json::json!([
                { "family": "image", "output_formats": image_needing },
                { "family": "audio", "output_formats": audio_needing }
            ]),
            "{entry}"
        );
    }
    // AAC takes only the sample rates its encoder writes.
    let m4a = family("audio")["formats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["id"] == "m4a")
        .unwrap()
        .clone();
    let rate = m4a["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["key"] == "sample_rate")
        .unwrap()
        .clone();
    assert_eq!(rate["control"], "choice");
    assert!(rate["values"]
        .as_array()
        .unwrap()
        .contains(&Value::from(44_100)));
}

/// A format added to the image table reaches the command line on its own:
/// QOI is listed both ways, PNG → QOI is a route, and a run makes the file.
#[test]
fn a_table_format_reaches_the_command_line() {
    let dir = tempfile::tempdir().unwrap();
    let caps = &lines(&zeroconverter(&["capabilities", "--json"], dir.path()))[0];
    let image = caps["families"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["family"] == "image")
        .expect("image family");
    let text = image.to_string();
    assert!(text.contains("\"qoi\""), "qoi missing: {text}");

    png(&dir.path().join("red.png"));
    std::fs::write(
        dir.path().join("job.json"),
        r#"{"schema":"zeroconverter.job/v0","inputs":["red.png"],"format":"qoi"}"#,
    )
    .unwrap();
    let out = zeroconverter(&["run", "--job", "job.json"], dir.path());
    assert_eq!(out.status.code(), Some(0));
    let bytes = std::fs::read(dir.path().join("red.qoi")).unwrap();
    assert!(bytes.starts_with(b"qoif"));
}

/// The v0 event stream, in full: what a script may rely on. Fields may be
/// added later; none of these may go away or change meaning.
#[test]
fn the_v0_event_stream_keeps_its_shape() {
    let dir = tempfile::tempdir().unwrap();
    png(&dir.path().join("red.png"));
    std::fs::write(
        dir.path().join("job.json"),
        r#"{"schema":"zeroconverter.job/v0","inputs":["red.png","nope.png"],"format":"webp"}"#,
    )
    .unwrap();
    let out = zeroconverter(&["run", "--job", "job.json"], dir.path());
    assert_eq!(out.status.code(), Some(1), "one item failed");
    let all = lines(&out);
    for line in &all {
        assert!(line["event"].is_string(), "{line}");
    }
    assert_eq!(all.first().unwrap()["event"], "job_started");
    assert_eq!(all.first().unwrap()["schema"], "zeroconverter.event/v0");
    assert_eq!(all.first().unwrap()["items"], 2);
    let result = all.last().unwrap();
    assert_eq!(result["event"], "result");
    assert_eq!(result["schema"], "zeroconverter.result/v0");
    assert_eq!(
        all.iter().filter(|l| l["event"] == "result").count(),
        1,
        "one result, last"
    );
    // One finished event per input, each naming its index.
    let finished: Vec<_> = all
        .iter()
        .filter(|l| l["event"] == "item_finished")
        .map(|l| l["item"]["index"].as_u64().expect("item.index"))
        .collect();
    let mut sorted = finished.clone();
    sorted.sort();
    assert_eq!(sorted, [0, 1], "{finished:?}");

    assert_eq!(result["summary"]["ok"], 1);
    assert_eq!(result["summary"]["failed"], 1);
    let items = result["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["status"], "ok");
    for key in ["rel_path", "bytes", "sha256"] {
        assert!(!items[0]["output"][key].is_null(), "output.{key}");
    }
    assert_eq!(items[1]["status"], "failed");
    for key in ["code", "message"] {
        assert!(items[1]["error"][key].is_string(), "error.{key}");
    }
    assert!(items[1]["retryable"].is_string());
}

/// Every option the capabilities list advertises, with each listed value and
/// its default, is accepted by the family that reads it.
#[test]
fn advertised_image_options_are_accepted() {
    let dir = tempfile::tempdir().unwrap();
    png(&dir.path().join("red.png"));
    {
        let mut gif_file = std::fs::File::create(dir.path().join("dot.gif")).unwrap();
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            8,
            8,
            image::Rgba([200, 40, 40, 255]),
        ))
        .write_to(&mut gif_file, image::ImageFormat::Gif)
        .unwrap();
    }
    let caps = &lines(&zeroconverter(&["capabilities", "--json"], dir.path()))[0];
    let image = caps["families"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["family"] == "image")
        .unwrap();
    let png_outputs: Vec<&str> = image["routes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["input"] == "png")
        .unwrap()["outputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let options = image["options"].as_array().expect("image options");
    assert!(!options.is_empty());
    for option in options {
        let key = option["key"].as_str().unwrap();
        let format = option["formats"][0].as_str().unwrap_or("webp");
        let input = if png_outputs.contains(&format) {
            "red.png"
        } else {
            "dot.gif"
        };
        let mut values: Vec<Value> = option["values"].as_array().cloned().unwrap_or_default();
        if !option["default"].is_null() {
            values.push(option["default"].clone());
        }
        if values.is_empty() {
            values.push(option.get("min").cloned().unwrap_or(serde_json::json!(4)));
        }
        for value in values {
            let mut opts = serde_json::json!({ "resize_width": 4, "resize_height": 4 });
            opts[key] = value.clone();
            let job = serde_json::json!({
                "schema": "zeroconverter.job/v0",
                "inputs": [input],
                "format": format,
                "options": opts,
            });
            std::fs::write(dir.path().join("job.json"), job.to_string()).unwrap();
            let out = zeroconverter(&["validate", "--job", "job.json"], dir.path());
            assert_eq!(
                lines(&out)[0]["items"][0]["status"],
                "valid",
                "{key} = {value} for {format}: {}",
                String::from_utf8_lossy(&out.stdout)
            );
        }
    }
}

#[test]
fn validate_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    png(&dir.path().join("red.png"));
    std::fs::write(
        dir.path().join("job.json"),
        r#"{"schema":"zeroconverter.job/v0","inputs":["red.png"],"format":"jpg"}"#,
    )
    .unwrap();
    let out = zeroconverter(&["validate", "--job", "job.json"], dir.path());
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(lines(&out)[0]["items"][0]["status"], "valid");
    assert!(!dir.path().join("red.jpg").exists());
}

#[test]
fn a_bad_job_file_exits_2() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("job.json"),
        r#"{"schema":"other/v9","inputs":[],"format":"x"}"#,
    )
    .unwrap();
    let out = zeroconverter(&["run", "--job", "job.json"], dir.path());
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(lines(&out)[0]["error"]["code"], "invalid_job");

    for job in [
        r#"{"schema":"zeroconverter.job/v0","inputs":["a.png"],"format":""}"#,
        r#"{"schema":"zeroconverter.job/v0","inputs":[""],"format":"webp"}"#,
    ] {
        std::fs::write(dir.path().join("job.json"), job).unwrap();
        let out = zeroconverter(&["run", "--job", "job.json"], dir.path());
        assert_eq!(out.status.code(), Some(2), "{job}");
        assert_eq!(lines(&out)[0]["error"]["code"], "invalid_job", "{job}");
    }

    let unknown = zeroconverter(&["frobnicate"], dir.path());
    assert_eq!(unknown.status.code(), Some(2));
    assert!(unknown.stdout.is_empty());
}

#[test]
fn a_large_input_needs_consent() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::File::create(dir.path().join("big.wav"))
        .unwrap()
        .set_len(100 * 1024 * 1024 + 1)
        .unwrap();
    std::fs::write(
        dir.path().join("job.json"),
        r#"{"schema":"zeroconverter.job/v0","inputs":["big.wav"],"format":"flac"}"#,
    )
    .unwrap();
    let out = zeroconverter(&["validate", "--job", "job.json"], dir.path());
    assert_eq!(out.status.code(), Some(1));
    let item = &lines(&out)[0]["items"][0];
    assert_eq!(item["error"]["code"], "consent_required", "{item}");
    assert_eq!(item["retryable"], false);
}

/// docs/schema/zeroconverter.job.v0.json lists exactly the fields the CLI
/// accepts: a job with all of them is read, one more field is refused.
#[test]
fn the_job_schema_matches_the_job_file() {
    let schema: Value = serde_json::from_str(
        &std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../docs/schema/zeroconverter.job.v0.json"
        ))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(schema["additionalProperties"], false);
    let dir = tempfile::tempdir().unwrap();
    png(&dir.path().join("red.png"));
    let mut job = serde_json::json!({
        "schema": "zeroconverter.job/v0",
        "inputs": ["red.png"],
        "format": "webp",
        "output_dir": ".",
        "options": { "quality": 80 },
        "overwrite": false,
        "confirm_large": false,
    });
    let fields: Vec<&String> = schema["properties"].as_object().unwrap().keys().collect();
    let mut sent: Vec<&String> = job.as_object().unwrap().keys().collect();
    let mut fields_sorted = fields.clone();
    fields_sorted.sort();
    sent.sort();
    assert_eq!(fields_sorted, sent, "update the schema or this test");
    for required in schema["required"].as_array().unwrap() {
        assert!(job.get(required.as_str().unwrap()).is_some());
    }

    let write = |job: &Value| std::fs::write(dir.path().join("job.json"), job.to_string()).unwrap();
    write(&job);
    let out = zeroconverter(&["validate", "--job", "job.json"], dir.path());
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    job["extra"] = true.into();
    write(&job);
    let out = zeroconverter(&["validate", "--job", "job.json"], dir.path());
    assert_eq!(out.status.code(), Some(2));
}

/// Relative inputs and output_dir resolve once against the current folder
/// (not `out/out/...` or `textures/textures/...`).
#[test]
fn relative_paths_are_resolved_once() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("textures")).unwrap();
    std::fs::create_dir(dir.path().join("out")).unwrap();
    png(&dir.path().join("textures").join("rock.png"));

    let job = r#"{"schema":"zeroconverter.job/v0","inputs":["textures/rock.png"],"format":"webp","output_dir":"out"}"#;
    std::fs::write(dir.path().join("job.json"), job).unwrap();
    let out = zeroconverter(&["run", "--job", "job.json"], dir.path());
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(dir.path().join("out").join("rock.webp").is_file());
    assert!(!dir.path().join("out").join("out").exists());
    assert_eq!(
        lines(&out).last().unwrap()["items"][0]["output"]["rel_path"],
        "rock.webp"
    );

    let job = r#"{"schema":"zeroconverter.job/v0","inputs":["textures/rock.png"],"format":"bmp"}"#;
    std::fs::write(dir.path().join("job.json"), job).unwrap();
    let out = zeroconverter(&["run", "--job", "job.json"], dir.path());
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(dir.path().join("textures").join("rock.bmp").is_file());
    assert!(!dir.path().join("textures").join("textures").exists());
}

/// With overwrite on, an output never replaces another input of the job.
#[test]
fn overwrite_keeps_the_jobs_other_inputs() {
    let dir = tempfile::tempdir().unwrap();
    png(&dir.path().join("a.png"));
    png(&dir.path().join("b.png"));
    std::fs::copy(dir.path().join("b.png"), dir.path().join("a.bmp")).unwrap();
    let before = std::fs::read(dir.path().join("a.bmp")).unwrap();
    // a.bmp is listed first so it is still an input when a.png is converted.
    let job = r#"{"schema":"zeroconverter.job/v0","inputs":["a.bmp","a.png"],"format":"bmp","overwrite":true}"#;
    std::fs::write(dir.path().join("job.json"), job).unwrap();
    let out = zeroconverter(&["run", "--job", "job.json"], dir.path());
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert_eq!(std::fs::read(dir.path().join("a.bmp")).unwrap(), before);
    let result = lines(&out).pop().unwrap();
    assert_ne!(result["items"][1]["output"]["rel_path"], "a.bmp");
}

/// Two inputs with one stem and one output folder get distinct names, with
/// overwrite on or off. An existing file may still be replaced by the first.
fn same_stem_job(dir: &Path, overwrite: bool) -> Vec<Value> {
    for d in ["a", "b", "out"] {
        std::fs::create_dir_all(dir.join(d)).unwrap();
    }
    png(&dir.join("a").join("rock.png"));
    image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 200, 40, 255]))
        .save(dir.join("b").join("rock.png"))
        .unwrap();
    let job = format!(
        r#"{{"schema":"zeroconverter.job/v0","inputs":["a/rock.png","b/rock.png"],"format":"webp","output_dir":"out","overwrite":{overwrite}}}"#
    );
    std::fs::write(dir.join("job.json"), job).unwrap();
    let validated = zeroconverter(&["validate", "--job", "job.json"], dir);
    assert_eq!(
        validated.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&validated.stdout)
    );
    let out = zeroconverter(&["run", "--job", "job.json"], dir);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    lines(&out)
}

#[test]
fn same_stem_inputs_get_distinct_names_with_overwrite_on_or_off() {
    for overwrite in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let all = same_stem_job(dir.path(), overwrite);
        let result = all.last().unwrap();
        assert_eq!(result["summary"]["ok"], 2, "overwrite={overwrite}");
        assert_eq!(result["items"][0]["output"]["rel_path"], "rock.webp");
        assert_eq!(result["items"][1]["output"]["rel_path"], "rock (1).webp");
        let (first, second) = (
            std::fs::read(dir.path().join("out").join("rock.webp")).unwrap(),
            std::fs::read(dir.path().join("out").join("rock (1).webp")).unwrap(),
        );
        assert_ne!(first, second, "overwrite={overwrite}");
    }
}

#[test]
fn overwrite_replaces_an_old_file_once_then_numbers_the_next() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("out")).unwrap();
    std::fs::write(dir.path().join("out").join("rock.webp"), b"old").unwrap();
    let all = same_stem_job(dir.path(), true);
    let result = all.last().unwrap();
    assert_eq!(result["items"][0]["output"]["rel_path"], "rock.webp");
    assert_eq!(result["items"][1]["output"]["rel_path"], "rock (1).webp");
    assert_ne!(
        std::fs::read(dir.path().join("out").join("rock.webp")).unwrap(),
        b"old"
    );
}

#[test]
fn unknown_or_extra_arguments_exit_2() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["version", "--yaml"][..],
        &["run"][..],
        &["run", "--job"][..],
        &["run", "--job", "a.json", "--job", "b.json"][..],
        &["capabilities", "--json", "extra"][..],
    ] {
        let out = zeroconverter(args, dir.path());
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
    }
}

#[cfg(feature = "heic")]
mod heic_cli_tests {
    use super::*;

    // Minimal self-generated 16x16 8-bit 4:2:0 four-quadrant HEIC fixture
    // (matches `zeroconverter_core::handlers::image::formats::heic::tests::HEIC_FIXTURE`).
    const HEIC_FIXTURE: &[u8] = &[
        0x00, 0x00, 0x00, 0x14, b'f', b't', b'y', b'p', b'h', b'e', b'i', b'c', 0x00, 0x00, 0x00,
        0x00, b'm', b'i', b'f', b'1', 0x00, 0x00, 0x01, 0x28, b'm', b'e', b't', b'a', 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x21, b'h', b'd', b'l', b'r', 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, b'p', b'i', b'c', b't', 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0e, b'p', b'i', b't', b'm', 0x00, 0x00,
        0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x22, b'i', b'i', b'n', b'f', 0x00, 0x00, 0x00,
        0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x14, b'i', b'n', b'f', b'e', 0x02, 0x00, 0x00, 0x00,
        0x00, 0x01, 0x00, 0x00, b'h', b'v', b'c', b'1', 0x00, 0x00, 0x00, 0x1e, b'i', b'l', b'o',
        b'c', 0x00, 0x00, 0x00, 0x00, 0x44, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01,
        0x00, 0x00, 0x01, 0x44, 0x00, 0x00, 0x00, 0x41, 0x00, 0x00, 0x00, 0xad, b'i', b'p', b'r',
        b'p', 0x00, 0x00, 0x00, 0x90, b'i', b'p', b'c', b'o', 0x00, 0x00, 0x00, 0x14, b'i', b's',
        b'p', b'e', 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x10, 0x00,
        0x00, 0x00, 0x74, b'h', b'v', b'c', b'C', 0x01, 0x01, 0x60, 0x00, 0x00, 0x00, 0x90, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x1e, 0xf0, 0x00, 0xfc, 0xfd, 0xf8, 0xf8, 0x00, 0x00, 0x0f, 0x03,
        0xa0, 0x00, 0x01, 0x00, 0x18, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00,
        0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0x95, 0x98, 0x09, 0xa1,
        0x00, 0x01, 0x00, 0x28, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00,
        0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x1e, 0xa0, 0x88, 0x45, 0x96, 0x56, 0x6a, 0xbc, 0xaf,
        0x01, 0x68, 0x08, 0x00, 0x00, 0x03, 0x00, 0x08, 0x00, 0x00, 0x03, 0x00, 0xc8, 0x40, 0xa2,
        0x00, 0x01, 0x00, 0x06, 0x44, 0x01, 0xc1, 0x71, 0xa1, 0x12, 0x00, 0x00, 0x00, 0x15, b'i',
        b'p', b'm', b'a', 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x02, 0x01,
        0x82, 0x00, 0x00, 0x00, 0x49, b'm', b'd', b'a', b't', 0x00, 0x00, 0x00, 0x3d, 0x28, 0x01,
        0xaf, 0x04, 0x78, 0x3d, 0xa3, 0xaf, 0xe0, 0x7b, 0xba, 0x3d, 0xef, 0xdf, 0xa7, 0xab, 0x1e,
        0x96, 0xf5, 0xde, 0x04, 0x5d, 0x3c, 0xdb, 0xbe, 0x08, 0x14, 0x91, 0x1a, 0x79, 0xe4, 0xc7,
        0x18, 0xe7, 0x65, 0xff, 0x1e, 0x4d, 0x46, 0xe9, 0x79, 0xd5, 0x5c, 0x6d, 0xac, 0x67, 0xb8,
        0x96, 0x3f, 0x85, 0xf6, 0x6d, 0x0e, 0x37, 0xb6, 0x2a, 0x59, 0xb6, 0x29, 0x93, 0xe0,
    ];

    fn zeroconverter_offline(args: &[&str], dir: &Path, empty_appdata: &Path) -> Output {
        Command::new(env!("CARGO_BIN_EXE_zeroconverter"))
            .args(args)
            .current_dir(dir)
            .env("APPDATA", empty_appdata)
            .env("ZC_FFMPEG_DIR", empty_appdata.join("no-ffmpeg"))
            .output()
            .expect("run zeroconverter")
    }

    #[test]
    fn heic_capabilities_are_advertised_read_only_without_ffmpeg() {
        let dir = tempfile::tempdir().unwrap();
        let out = zeroconverter(&["capabilities", "--json"], dir.path());
        assert_eq!(out.status.code(), Some(0));
        let caps = &lines(&out)[0];

        let image = caps["families"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["family"] == "image")
            .unwrap();
        let heic = image["formats"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["id"] == "heic")
            .expect("heic format in capabilities");

        assert_eq!(heic["extension"], "heic");
        assert_eq!(heic["aliases"], serde_json::json!(["heif", "hif"]));
        assert_eq!(heic["read"], true);
        assert_eq!(heic["write"], false);
        assert_eq!(heic["needs_ffmpeg"], false);
        assert_eq!(heic["options"], serde_json::json!([]));

        let route = image["routes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["input"] == "heic")
            .expect("heic input route");
        let outputs: Vec<&str> = route["outputs"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(outputs.contains(&"png"));
        assert!(outputs.contains(&"jpg"));
        assert!(outputs.contains(&"webp"));
        assert!(!outputs.contains(&"heic"));

        for r in image["routes"].as_array().unwrap() {
            assert!(
                !r["outputs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|o| o == "heic" || o == "heif" || o == "hif"),
                "heic must not appear as an output route: {r}"
            );
        }
    }

    #[test]
    fn heic_heif_and_hif_validate_and_convert_to_png_and_jpg_offline() {
        let dir = tempfile::tempdir().unwrap();
        let empty_appdata = tempfile::tempdir().unwrap();
        let out_png = dir.path().join("out_png");
        let out_jpg = dir.path().join("out_jpg");
        std::fs::create_dir_all(&out_png).unwrap();
        std::fs::create_dir_all(&out_jpg).unwrap();

        let inputs = ["sample.heic", "sample.heif", "sample.hif"];
        for name in inputs {
            std::fs::write(dir.path().join(name), HEIC_FIXTURE).unwrap();
        }

        for (target, out_dir) in [("png", "out_png"), ("jpg", "out_jpg")] {
            let job = serde_json::json!({
                "schema": "zeroconverter.job/v0",
                "inputs": inputs,
                "format": target,
                "output_dir": out_dir,
            });
            std::fs::write(dir.path().join("job.json"), job.to_string()).unwrap();

            let val_out = zeroconverter_offline(
                &["validate", "--job", "job.json"],
                dir.path(),
                empty_appdata.path(),
            );
            assert_eq!(
                val_out.status.code(),
                Some(0),
                "validate {target}: {}",
                String::from_utf8_lossy(&val_out.stdout)
            );
            let val_json = &lines(&val_out)[0];
            assert_eq!(val_json["summary"]["valid"], 3);
            assert_eq!(val_json["summary"]["invalid"], 0);

            let run_out = zeroconverter_offline(
                &["run", "--job", "job.json"],
                dir.path(),
                empty_appdata.path(),
            );
            assert_eq!(
                run_out.status.code(),
                Some(0),
                "run {target}: {}",
                String::from_utf8_lossy(&run_out.stdout)
            );
            let result = lines(&run_out).pop().unwrap();
            assert_eq!(result["summary"]["ok"], 3);
            assert_eq!(result["summary"]["failed"], 0);

            for (idx, item) in result["items"].as_array().unwrap().iter().enumerate() {
                assert_eq!(item["status"], "ok", "item {idx} for {target}");
                assert_eq!(item["output"]["sha256"].as_str().unwrap().len(), 64);
                let out_path = Path::new(item["output"]["path"].as_str().unwrap());
                assert!(out_path.is_file(), "missing output {}", out_path.display());
                if target == "png" {
                    let img = image::open(out_path).unwrap().to_rgb8();
                    assert_eq!(img.dimensions(), (16, 16));
                    assert!(img.get_pixel(3, 3).0[0] > 180 && img.get_pixel(3, 3).0[1] < 60);
                    assert!(img.get_pixel(12, 3).0[1] > 160 && img.get_pixel(12, 3).0[0] < 60);
                }
            }
        }

        assert!(out_png.join("sample.png").is_file());
        assert!(out_png.join("sample (1).png").is_file());
        assert!(out_png.join("sample (2).png").is_file());
        assert!(out_jpg.join("sample.jpg").is_file());
        assert!(out_jpg.join("sample (1).jpg").is_file());
        assert!(out_jpg.join("sample (2).jpg").is_file());
    }

    #[test]
    fn malformed_heic_fails_cleanly_without_panicking() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("broken.heic"), &HEIC_FIXTURE[..32]).unwrap();
        std::fs::write(
            dir.path().join("job.json"),
            r#"{"schema":"zeroconverter.job/v0","inputs":["broken.heic"],"format":"png"}"#,
        )
        .unwrap();

        let val_out = zeroconverter(&["validate", "--job", "job.json"], dir.path());
        assert_eq!(val_out.status.code(), Some(1));
        let val_json = &lines(&val_out)[0];
        assert_eq!(val_json["summary"]["invalid"], 1);
        assert_eq!(val_json["items"][0]["status"], "invalid");
        assert!(!val_json["items"][0]["error"]["code"]
            .as_str()
            .unwrap()
            .is_empty());

        let run_out = zeroconverter(&["run", "--job", "job.json"], dir.path());
        assert_eq!(run_out.status.code(), Some(1));
        let result = lines(&run_out).pop().unwrap();
        assert_eq!(result["summary"]["failed"], 1);
        assert_eq!(result["items"][0]["status"], "failed");
        assert!(!result["items"][0]["error"]["code"]
            .as_str()
            .unwrap()
            .is_empty());
        assert!(!dir.path().join("broken.png").exists());
    }

    #[test]
    fn converting_to_heic_is_rejected_as_read_only() {
        let dir = tempfile::tempdir().unwrap();
        png(&dir.path().join("red.png"));

        for target in ["heic", "heif", "hif"] {
            let job = serde_json::json!({
                "schema": "zeroconverter.job/v0",
                "inputs": ["red.png"],
                "format": target,
            });
            std::fs::write(dir.path().join("job.json"), job.to_string()).unwrap();

            let val_out = zeroconverter(&["validate", "--job", "job.json"], dir.path());
            assert_eq!(val_out.status.code(), Some(1), "target={target}");
            let val_item = &lines(&val_out)[0]["items"][0];
            assert_eq!(val_item["status"], "invalid");
            assert_eq!(val_item["retryable"], false);
            assert_eq!(val_item["error"]["code"], "invalid_request");

            let run_out = zeroconverter(&["run", "--job", "job.json"], dir.path());
            assert_eq!(run_out.status.code(), Some(1), "target={target}");
            let run_item = &lines(&run_out).pop().unwrap()["items"][0];
            assert_eq!(run_item["status"], "failed");
            assert_eq!(run_item["retryable"], false);
            assert_eq!(run_item["error"]["code"], "invalid_request");
            assert!(!dir.path().join(format!("red.{target}")).exists());
        }
    }
}
