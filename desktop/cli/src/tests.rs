use super::*;
use rmcp::model::ContentBlock;

#[test]
fn partial_and_cancelled_jobs_exit_nonzero_with_the_final_result() {
    assert_eq!(
        job_exit(&json!({"status":"completed","result":{"errors":[]}})),
        0
    );
    assert_eq!(
        job_exit(&json!({"status":"completed","result":{"scan":{"errors":[]},"previews":{"failed":0}}})),
        0
    );
    for job in [
        json!({"status":"completed","result":{"errors":[{"id":1}]}}),
        json!({"status":"completed","result":{"scan":{"errors":["unreadable folder"]},"previews":{"failed":0}}}),
        json!({"status":"completed","result":{"errors":[],"previews":{"failed":1}}}),
        json!({"status":"completed","result":{"previews":{"failed":0,"paused":true}}}),
        json!({"status":"failed","error":"missing source"}),
        json!({"status":"cancelled"}),
    ] {
        assert_eq!(job_exit(&job), 6);
    }
}

#[test]
fn results_keep_image_bytes_and_never_overwrite_an_existing_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("preview.jpg");
    let bytes = [0xff, 0xd8, 0xff, 0xd9];
    let mut result = CallToolResult::structured(json!({"id":23,"revision":7}));
    result
        .content
        .push(ContentBlock::image(STANDARD.encode(bytes), "image/jpeg"));
    let inline = result_value(result.clone(), None).unwrap();
    assert_eq!(inline["structuredContent"]["revision"], 7);
    assert_eq!(inline["content"][1]["data"], STANDARD.encode(bytes));
    let first = output_file(&path).unwrap();
    let racing = output_file(&path).unwrap();
    let saved = result_value(result.clone(), Some((&path, first))).unwrap();
    assert_eq!(saved["revision"], 7);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    std::fs::write(&path, b"new owner").unwrap();
    assert!(result_value(result, Some((&path, racing))).is_err());
    assert!(output_file(&path).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"new owner");
    let png = directory.path().join("comparison.png");
    let signature = b"\x89PNG\r\n\x1a\n";
    let mut comparison = CallToolResult::structured(json!({"image":"after"}));
    comparison.content.push(ContentBlock::image(STANDARD.encode(signature), "image/png"));
    result_value(comparison, Some((&png, output_file(&png).unwrap()))).unwrap();
    assert_eq!(std::fs::read(png).unwrap(), signature);
}

#[test]
fn malformed_or_conflicting_input_is_rejected_before_tool_execution() {
    assert!(Call::try_parse_from(["call", "any_tool", "--json", "{}", "--input", "-"]).is_err());
    let invalid = Call::try_parse_from(["call", "any_tool", "--json", "[]"]).unwrap();
    assert!(invalid.arguments().is_err());
    let duplicate = Call::try_parse_from([
        "call",
        "any_tool",
        "--if-catalog",
        "a",
        "--json",
        r#"{"expected_catalog":"b"}"#,
    ])
    .unwrap();
    assert!(duplicate.arguments().is_err());
}

#[tokio::test]
async fn malformed_json_is_an_input_error_even_when_the_app_is_offline() {
    for command in [
        vec!["openroomctl", "search_photos", "--json", "{"],
        vec!["openroomctl", "call", "search_photos", "--json", "{"],
    ] {
        let failure = run(Cli::try_parse_from(command).unwrap()).await.unwrap_err();
        assert_eq!(failure.exit, 2, "{}", failure.details);
    }
}
