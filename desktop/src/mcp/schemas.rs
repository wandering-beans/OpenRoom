use rmcp::model::{Tool, ToolAnnotations};
use serde_json::{Value, json};
use std::sync::LazyLock;

fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}
pub fn tools() -> &'static [Tool] {
    static TOOLS: LazyLock<Vec<Tool>> = LazyLock::new(build_tools);
    &TOOLS
}
fn build_tools() -> Vec<Tool> {
    let id = json!({"type":"integer","minimum":1});
    let ids = json!({"type":"array","items":id,"minItems":1,"maxItems":10000,"uniqueItems":true});
    let revision = json!({"type":"integer","minimum":0});
    let text = json!({"type":"string"});
    let query = object(
        json!({
            "ids":ids,"text":text,"extensions":{"type":"array","items":text},
            "rating":{"type":"integer","minimum":0,"maximum":5},"rating_mode":{"enum":["gte","eq","lte"],"default":"eq"},
            "flags":{"type":"array","items":{"enum":[-1,0,1]}},"labels":{"type":"array","items":{"enum":["","red","yellow","green","blue","purple"]}},
            "photo_color":{"type":"array","minItems":3,"maxItems":3,"items":{"type":"integer","minimum":0,"maximum":255},"description":"Filter by indexed photo color as [red, green, blue]"},
            "metadata":{"type":"object","additionalProperties":{"type":"array","items":text}},
            "root_id":id,"folder":text,"tags":{"type":"array","items":text},
            "added_from":{"type":"integer","description":"Unix milliseconds"},"added_to":{"type":"integer","description":"Unix milliseconds"},
            "include_missing":{"type":"boolean"},"sort":{"enum":["name","added","modified","size"]},"descending":{"type":"boolean"}
        }),
        &[],
    );
    let defaults = serde_json::to_value(openroom_develop::Settings::default()).unwrap();
    let properties = defaults
        .as_object()
        .unwrap()
        .iter()
        .filter(|(name, _)| name.as_str() != "version")
        .map(|(name, value)| {
            let kind = match value {
                Value::Bool(_) => "boolean",
                Value::Number(_) => "number",
                Value::Array(_) => "array",
                Value::String(_) => "string",
                _ => "object",
            };
            use openroom_develop::film::FilmLook::*;
            let mut field = match name.as_str() {
                "film_look" => json!({
                    "type": ["string", "null"],
                    "enum": [
                        Portra, Pro400H, TriX, Velvia, Provia, Ultramax, Gold200,
                        PortraV1, PortraV2, Pro400HV1, TriXV1, TriXV2, VelviaV1, VelviaV2,
                        ProviaV1, UltramaxV1, UltramaxV2, Gold200V1,
                        null
                    ]
                }),
                "lens_model" => json!({"type":["string","null"],"minLength":1}),
                "film_base" => json!({"type":["array","null"],"minItems":3,"maxItems":3,"items":{"type":"integer","minimum":1,"maximum":255},"description":"Unexposed film base sampled in sRGB, before inversion."}),
                "raw_temperature" | "raster_temperature" | "raster_reference_temperature" =>
                    json!({"type":["number","null"],"minimum":2000,"maximum":60000,"description":"Color temperature in kelvin. Use raw_temperature for RAW and raster_temperature for rendered images."}),
                "exposure" => json!({"type":"number","minimum":-5,"maximum":5,"description":"Exposure compensation in EV"}),
                "grading" => json!({"type":"array","minItems":4,"maxItems":4,
                    "description":"Shadows, midtones, highlights, global. Each is [hue in degrees, saturation, luminance]. Preserve untouched zones from get_develop_settings.",
                    "items":{"type":"array","minItems":3,"maxItems":3,"prefixItems":[
                        {"type":"number","minimum":0,"maximum":360},{"type":"number","minimum":0,"maximum":100},{"type":"number","minimum":-100,"maximum":100}
                    ]}}),
                "quarter_turns" => json!({"type":"integer","minimum":0,"maximum":3}),
                _ => json!({"type":kind}),
            };
            field["default"] = value.clone();
            (name.clone(), field)
        })
        .collect::<serde_json::Map<_, _>>();
    let mut patch = object(Value::Object(properties), &[]);
    patch["minProperties"] = json!(1);
    patch["description"] = json!(
        "Top-level development fields to replace; omitted fields stay unchanged. Exposure: -5..5 EV. Use get_develop_settings for current values. Arrays replace the entire field. Values are validated by OpenRoom."
    );
    let border = object(
        json!({
            "color":{"enum":["white","black"]},
            "aspect_ratio":{"anyOf":[{"const":0},{"type":"number","minimum":0.5,"maximum":2}],"description":"Finished width / height; 0 keeps the photo ratio. Adds at least 4% short-edge margin on all sides."}
        }),
        &["color", "aspect_ratio"],
    );
    let options = object(
        json!({"quality":{"type":"integer","minimum":1,"maximum":100,"default":92},"long_edge":{"type":"integer","minimum":0,"maximum":65535,"default":0},
            "max_bytes":{"type":"integer","minimum":0,"default":0,"description":"Maximum output file size in bytes; 0 disables the limit"},"border":{"anyOf":[{"type":"null"},border]}}),
        &[],
    );
    let mut visible_query = query.clone();
    visible_query["properties"]["rating_mode"]["default"] = json!("gte");
    for field in ["added_from", "added_to", "tags", "include_missing"] {
        visible_query["properties"].as_object_mut().unwrap().remove(field);
    }
    let point = json!({"type":"array","minItems":2,"maxItems":2,"items":{"type":"number","minimum":0,"maximum":1}});
    let definitions = vec![
        ("sync_develop_settings", "Copy specified Develop fields from a saved source revision to the target photo IDs in a single transaction.",
            json!({"id":id, "expected_revision":revision, "ids":ids, "fields":{"type":"array","items":text,"minItems":1}}),
            vec!["id","expected_revision","ids","fields"]),
        ("import_photos", "Import only these absolute photo paths, keeping originals in place.",
            json!({"paths":{"type":"array","items":text,"minItems":1,"maxItems":10000}}), vec!["paths"]),
        ("index_photo_colors", "Index a batch of catalog thumbnail colors. Pass after from each result until more is false.",
            json!({"after":revision}), vec![]),
        ("backup_catalog", "Save a new catalog and preview backup at an absolute .openroom destination.",
            json!({"destination":text}), vec!["destination"]),
        ("save_snapshot", "Save the current development settings as a named snapshot for this photo.",
            json!({"id":id,"name":text}), vec!["id", "name"]),
        ("list_snapshots", "List named snapshots for one photo including their settings.",
            json!({"id":id}), vec!["id"]),
        ("restore_snapshot", "Restore a snapshot belonging to the photo as a new history entry.",
            json!({"id":id,"snapshot_id":id,"expected_revision":revision}), vec!["id", "snapshot_id", "expected_revision"]),
        ("rename_recipe", "Rename a saved preset or snapshot by its database ID.",
            json!({"id":id,"name":text}), vec!["id", "name"]),
        ("delete_recipe", "Delete a saved preset or snapshot by its database ID.",
            json!({"id":id}), vec!["id"]),
        ("rename_history", "Rename an existing development history entry.",
            json!({"id":id,"photo_id":id,"name":text}), vec!["id", "photo_id", "name"]),
        ("start_denoise", "Start a local, RAW denoise trial for Bayer or X-Trans. No trained weights are used. Poll get_job. Each new trial replaces the previous MCP trial.",
            json!({"id":id,"strength":{"type":"integer","minimum":0,"maximum":100,"default":100}}), vec!["id"]),
        ("denoise_comparison", "Return the before or after image from the completed denoise trial.",
            json!({"token":text,"image":{"enum":["before","after"]}}), vec!["token", "image"]),
        ("finish_denoise", "Accept the completed trial as a separate DNG or discard the trial.",
            json!({"id":id,"token":text,"action":{"enum":["accept","discard"]}}), vec!["id", "token", "action"]),
        ("measure_photo", "Measure saved photo settings and return a candidate patch without saving. Points are normalized. Film base uses the uncropped scan; repair source uses the selected repair index.",
            json!({"id":id,"kind":{"enum":["gray_point","film_base","straighten","repair_source"]},"point":point,"index":revision}), vec!["id", "kind"]),
        ("select_all_photos", "Select all photos matching the current visible filter across all pages.",
            json!({}), vec![]),
        ("set_library_filter", "Replace the visible library filters and sort order; omit query to reset. Use visible GUI filter fields.",
            json!({"query":visible_query}), vec![]),
        ("workspace_display", "Set a panel visibility or zoom and center the loupe at a normalized photo coordinate.",
            json!({"panel":{"enum":["left","right","bottom","top","filters"]},"visible":{"type":"boolean"},"zoom":{"type":"number","minimum":0,"maximum":4},"center":point}), vec![]),
        ("compare_action", "Swap the reference and candidate, promote the candidate, or link zoom and pan in Compare.",
            json!({"action":{"enum":["swap","promote","link"]},"enabled":{"type":"boolean"}}), vec!["action"]),
        ("develop_action", "Operate on the active Develop photo. Built-ins: neutral, mono, vivid, negative. Snapshot compare requires snapshot_id. Auto-sync requires enabled.",
            json!({"id":id,"action":{"enum":["builtin","compare_snapshot","compare_history","end_compare","auto_sync","undo","redo","before"]},"preset":{"enum":["neutral","mono","vivid","negative"]},"snapshot_id":id,"history_id":id,"enabled":{"type":"boolean"}}), vec!["id", "action"]),
        ("preset_file", "Import a JSON preset with a name or export an existing preset by id using the local file dialog.",
            json!({"action":{"enum":["import","export"]},"name":text,"id":id}), vec!["action"]),
        ("relink_folder", "Reconnect a root_id and optional relative folder, or a parent folder path with its registered child root_ids. The user chooses its new location in OpenRoom.",
            json!({"root_id":id,"root_ids":ids,"folder":text}), vec![]),
        ("request_photo_removal", "Remove catalog entries or move registered originals to the OS trash. Select photo ids, a root_id with optional relative folder, or a parent folder with child root_ids. OpenRoom confirms every request.",
            json!({"ids":ids,"root_id":id,"root_ids":ids,"folder":text,"mode":{"enum":["catalog","trash"]}}), vec!["mode"]),
        ("request_catalog_switch", "Ask locally to open or create a catalog using the file chooser and restart OpenRoom. Reconnect after restart.",
            json!({"create":{"type":"boolean"}}), vec!["create"]),
        ("request_update", "Check for an update; install and restart only after local confirmation of the offered version. Reconnect after restart.",
            json!({"install":{"type":"boolean"}}), vec![]),
        ("preferences_action", "Read preferences or change language, automatic updates, port, token or server status. Connection changes need confirmation; reconnect after changes. Initial enablement is local.",
            json!({"action":{"enum":["read","language","auto_update","port","rotate_token","stop"]},"language":{"enum":["ja","en"]},"enabled":{"type":"boolean"},"port":{"type":"integer","minimum":1,"maximum":65535}}), vec!["action"]),

        (
            "get_app_state",
            "Read the open catalog, selection, view, filters, unsaved state and MCP jobs.",
            json!({}),
            vec![],
        ),
        (
            "select_photos",
            "Show these catalog photos as an AI selection and select the first ID. Replaces the visible filter; the user can clear it.",
            json!({"ids":{"type":"array","items":id,"minItems":1,"maxItems":10000,"uniqueItems":true}}),
            vec!["ids"],
        ),
        (
            "set_view",
            "Switch the application to grid, loupe, compare, survey or develop.",
            json!({"view":{"enum":["grid","loupe","compare","survey","develop"]}}),
            vec!["view"],
        ),
        (
            "list_roots",
            "List registered photo folders.",
            json!({}),
            vec![],
        ),
        (
            "list_folders",
            "List catalog folders and photo counts without scanning disk.",
            json!({}),
            vec![],
        ),
        (
            "search_photos",
            "Search saved catalog data. Return up to 200 photos and an opaque cursor. Reuse the same query with next; restart if the catalog changed.",
            json!({"query":query,"limit":{"type":"integer","minimum":1,"maximum":200,"default":200},"cursor":{"type":"object","description":"Pass next from the previous page unchanged"}}),
            vec![],
        ),
        (
            "count_photos",
            "Count photos matching saved catalog data.",
            json!({"query":query}),
            vec![],
        ),
        (
            "get_photo",
            "Get saved photo details, rating, tags and memo.",
            json!({"id":id}),
            vec!["id"],
        ),
        (
            "get_metadata",
            "Read photo metadata, including GPS when present. Only catalog photo IDs are accepted.",
            json!({"id":id}),
            vec!["id"],
        ),
        (
            "get_metadata_facets",
            "Get indexed metadata values and counts. indexing_required indicates incomplete metadata indexing.",
            json!({"query":query,"field":{"enum":["date","camera","lens","iso","aperture","focal","label","extension"]}}),
            vec!["field"],
        ),
        (
            "add_root",
            "Register an absolute photo folder without moving originals. Use start_scan to index it.",
            json!({"path":text}),
            vec!["path"],
        ),
        (
            "start_scan",
            "Start a folder scan. Omit root_id to scan all roots. Returns a job; poll get_job.",
            json!({"root_id":id}),
            vec![],
        ),
        (
            "start_metadata_index",
            "Index metadata in the query's root/folder scope. Other filters are ignored to include unindexed photos. Returns a job.",
            json!({"query":query}),
            vec![],
        ),
        (
            "update_photo_attributes",
            "Atomically update rating, flag or label. Omitted fields remain unchanged; an empty label clears it.",
            json!({"ids":ids,"rating":{"type":"integer","minimum":0,"maximum":5},"flag":{"enum":[-1,0,1]},"label":{"enum":["","red","yellow","green","blue","purple"]}}),
            vec!["ids"],
        ),
        (
            "update_annotations",
            "Atomically replace only supplied annotation fields for up to 500 photos. Empty tags or memo explicitly clears that field.",
            json!({"ids":{"type":"array","items":id,"minItems":1,"maxItems":500,"uniqueItems":true},"patch":object(json!({"tags":{"type":"array","items":text,"maxItems":100},"rating":{"type":"integer","minimum":0,"maximum":5},"memo":text}),&[])}),
            vec!["ids", "patch"],
        ),
        (
            "get_develop_settings",
            "Read saved development settings, revision and defaults. Unsaved GUI edits are reported separately by get_app_state.",
            json!({"id":id}),
            vec!["id"],
        ),
        (
            "preview_photo",
            "Return a JPEG image using saved settings plus an optional temporary patch. Does not save. Uses a 384 or 1600 pixel working image.",
            json!({"id":id,"patch":patch,"bound":{"enum":[384,1600],"default":1600}}),
            vec!["id"],
        ),
        (
            "update_develop_settings",
            "Apply a partial development edit and append history. expected_revision must match; reload after conflicts.",
            json!({"id":id,"expected_revision":revision,"patch":patch}),
            vec!["id", "expected_revision", "patch"],
        ),
        (
            "list_presets",
            "List saved development presets and their partial settings.",
            json!({}),
            vec![],
        ),
        (
            "save_preset",
            "Save a named partial development preset.",
            json!({"name":text,"patch":patch}),
            vec!["name", "patch"],
        ),
        (
            "apply_preset",
            "Apply a preset to up to 500 photos atomically. Every target requires its current revision. Adds history without enabling GUI auto-sync.",
            json!({"preset_id":id,"targets":{"type":"array","minItems":1,"maxItems":500,"items":object(json!({"id":id,"expected_revision":revision}),&["id","expected_revision"])}}),
            vec!["preset_id", "targets"],
        ),
        (
            "list_develop_history",
            "List up to 11 retained history entries, newest first. Pass a history ID as before to return only older entries.",
            json!({"id":id,"before":id}),
            vec!["id"],
        ),
        (
            "restore_develop_history",
            "Restore an entry as a new edit; preserve later history and reject stale revisions.",
            json!({"id":id,"history_id":id,"expected_revision":revision}),
            vec!["id", "history_id", "expected_revision"],
        ),
        (
            "start_export",
            "Export saved settings to an existing absolute directory as <name>-<id>-edited.<ext>. Never overwrite files. JPEG or 16-bit PNG/TIFF omit source metadata. Optional naming supports {name}, {seq}, {id} and numbers collisions. RAW copies preserve original bytes and metadata. Returns a job; check errors as well as status.",
            json!({"ids":ids,"destination":text,"format":{"enum":["jpeg","png","tiff","raw"]},"naming":text,"options":options}),
            vec!["ids", "destination", "format"],
        ),
        (
            "get_job",
            "Read progress and final results. Jobs are retained for this application session, up to 100 entries.",
            json!({"job_id":text}),
            vec!["job_id"],
        ),
        (
            "cancel_job",
            "Request cancellation. Already committed edits or exported files remain; poll until the job stops.",
            json!({"job_id":text}),
            vec!["job_id"],
        ),
    ];
    definitions
        .into_iter()
        .map(|(name, description, mut properties, required)| {
            properties["expected_catalog"] = json!({"type":"string","description":"Only run in this catalog. Pass the exact catalog path returned by get_app_state, get_develop_settings or preview_photo."});
            let schema = object(properties, &required).as_object().unwrap().clone();
            let mut tool = Tool::new(name, description, schema);
            let read_only = !super::operations::is_mutation(name)
                && (!super::operations::is_desktop_action(name) || matches!(name, "get_app_state" | "measure_photo"))
                && name != "cancel_job";
            tool.annotations = Some(
                ToolAnnotations::new()
                    .read_only(read_only)
                    .destructive(!read_only)
                    .open_world(false),
            );
            tool
        })
        .collect()
}
