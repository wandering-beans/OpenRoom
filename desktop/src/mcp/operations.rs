//! Operations shared with the desktop's catalog, renderer, and export implementation.
use super::jobs::Jobs;
use crate::{AppState, Catalog};
use openroom_catalog::{AnnotationPatch, Cursor, HistoryEdit, Query};
use openroom_develop::Settings;
use anyhow::{Context, Result, bail, ensure};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct Operations {
    pub state: Arc<AppState>,
    pub denoise: crate::ai_denoise::DenoiseState,
    pub jobs: Arc<Jobs>,
    pub app: Option<tauri::AppHandle>,
    pub stop: CancellationToken,
    pub reads: Arc<tokio::sync::Semaphore>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Photo {
    id: i64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    #[serde(default)]
    query: Query,
    #[serde(default = "page_size")]
    limit: usize,
    cursor: Option<Cursor>,
}
fn page_size() -> usize {
    200
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueryInput {
    #[serde(default)]
    query: Query,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Attributes {
    ids: Vec<i64>,
    rating: Option<u8>,
    flag: Option<i8>,
    label: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Annotations {
    ids: Vec<i64>,
    patch: AnnotationPatch,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    id: i64,
    expected_revision: i64,
    patch: Value,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviewInput {
    id: i64,
    patch: Option<Value>,
    #[serde(default = "preview_size")]
    bound: u32,
}
fn preview_size() -> u32 {
    1600
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryInput {
    id: i64,
    before: Option<i64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Restore {
    id: i64,
    history_id: i64,
    expected_revision: i64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PresetInput {
    name: String,
    patch: Value,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    id: i64,
    expected_revision: i64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyPreset {
    preset_id: i64,
    targets: Vec<Target>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RootInput {
    path: PathBuf,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScanInput {
    root_id: Option<i64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Facets {
    #[serde(default)]
    query: Query,
    field: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JobInput {
    job_id: String,
}

pub fn validate_ids(ids: &[i64], max: usize) -> Result<()> {
    let unique: HashSet<_> = ids.iter().collect();
    ensure!(
        !ids.is_empty()
            && ids.len() <= max
            && ids.iter().all(|id| *id > 0)
            && unique.len() == ids.len(),
        "Invalid or duplicate photo IDs (maximum {max})"
    );
    Ok(())
}
pub fn settings(catalog: &Catalog, id: i64) -> Result<(Settings, i64)> {
    let (recipe, revision) = catalog.develop_recipe(id)?;
    let settings = Settings::for_edit(recipe.as_deref().unwrap_or("{}"))?;
    Ok((settings, revision))
}
pub fn patched(settings: &Settings, patch: &Value) -> Result<Settings> {
    let fields = patch.as_object().context("patch must be an object")?;
    ensure!(
        !fields.is_empty() && !fields.contains_key("version"),
        "Provide settings to change; version cannot be changed"
    );
    let mut value = serde_json::to_value(settings)?;
    for (key, entry) in fields {
        ensure!(value.get(key).is_some(), "Unknown setting: {key}");
        value[key] = entry.clone();
    }
    let updated: Settings = serde_json::from_value(value)?;
    updated.validate()?;
    Ok(updated)
}
pub fn is_ui_operation(name: &str) -> bool {
    is_desktop_action(name) || is_mutation(name)
}
pub fn is_desktop_action(name: &str) -> bool {
    matches!(name, "get_app_state" | "select_photos" | "set_view" | "workspace_display"
        | "set_library_filter" | "select_all_photos" | "measure_photo" | "develop_action" | "compare_action"
        | "request_photo_removal" | "request_catalog_switch" | "request_update"
        | "preferences_action" | "preset_file" | "relink_folder")
}
pub fn is_mutation(name: &str) -> bool {
    matches!(
        name,
        "add_root" | "import_photos" | "index_photo_colors" | "save_snapshot" | "restore_snapshot" | "sync_develop_settings"
            | "rename_recipe" | "delete_recipe" | "rename_history" | "backup_catalog" | "start_denoise" | "finish_denoise"
            | "start_scan"
            | "start_metadata_index"
            | "update_photo_attributes"
            | "update_annotations"
            | "update_develop_settings"
            | "save_preset"
            | "apply_preset"
            | "restore_develop_history"
            | "start_export"
    )
}
impl Operations {
    pub async fn execute(&self, name: String, arguments: Value) -> Result<Value> {
        ensure!(!self.stop.is_cancelled(), "MCP server is stopped");
        let _permit = if matches!(name.as_str(), "preview_photo" | "get_metadata") {
            Some(self.reads.acquire().await?)
        } else {
            None
        };
        if matches!(
            name.as_str(),
            "start_scan" | "start_metadata_index" | "start_export" | "start_denoise"
        ) {
            return self.start_job(&name, arguments).await;
        }
        let operations = self.clone();
        tokio::task::spawn_blocking(move || operations.execute_blocking(&name, arguments)).await?
    }
    fn execute_blocking(&self, name: &str, args: Value) -> Result<Value> {
        ensure!(!self.stop.is_cancelled(), "MCP server is stopped");
        if name == "search_photos" {
            let input: Search = serde_json::from_value(args)?;
            ensure!((1..=200).contains(&input.limit), "limit must be 1..200");
            let page = self.state.with_search_catalog(&input.query, |catalog| {
                catalog.page(&input.query, input.limit, input.cursor.as_ref())
            })?;
            return Ok(serde_json::to_value(page)?);
        }
        if name == "count_photos" {
            let input: QueryInput = serde_json::from_value(args)?;
            let count = self.state.with_search_catalog(&input.query, |catalog| catalog.count(&input.query))?;
            return Ok(json!({"count":count}));
        }
        // Job controls and in-memory comparisons must also work while SQLite is busy.
        match name {
            "get_job" => {
                let input: JobInput = serde_json::from_value(args)?;
                Ok(serde_json::to_value(self.jobs.get(&input.job_id)?)?)
            }
            "cancel_job" => {
                let input: JobInput = serde_json::from_value(args)?;
                let job = self.jobs.cancel(&input.job_id, &self.state.library.batch_cancel)?;
                Ok(serde_json::to_value(job)?)
            }
            "backup_catalog" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input { destination: PathBuf }
                let input: Input = serde_json::from_value(args)?;
                ensure!(input.destination.is_absolute() && input.destination.extension().is_some_and(|e| e.eq_ignore_ascii_case("openroom")), "Use an absolute .openroom path");
                self.state.library.backup(&self.state.db, &input.destination)?;
                Ok(json!({"destination":input.destination}))
            }
            "denoise_comparison" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input { token: String, image: String }
                let input: Input = serde_json::from_value(args)?;
                ensure!(matches!(input.image.as_str(), "before" | "after"), "Select before or after");
                let bytes = self.denoise.comparison(&input.token, input.image == "after")?;
                Ok(json!({"image":input.image,"image_base64":base64::engine::general_purpose::STANDARD.encode(bytes)}))
            }
            "finish_denoise" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input { id: i64, token: String, action: String }
                let input: Input = serde_json::from_value(args)?;
                match input.action.as_str() {
                    "accept" => {
                        let id = crate::ai_denoise::accept_trial(&self.state, &self.denoise, input.id, &input.token)?;
                        Ok(json!({"id":id,"updated_ids":[id]}))
                    }
                    "discard" => { self.denoise.discard_candidate(input.id, &input.token)?; Ok(json!({"discarded":true})) }
                    _ => bail!("Expected accept or discard"),
                }
            }
            _ => self.state.with_catalog(|catalog| self.execute_catalog(catalog, name, args)),
        }
    }

    fn execute_catalog(&self, catalog: &mut Catalog, name: &str, args: Value) -> Result<Value> {
        match name {
            "list_roots" => Ok(json!({"roots":catalog.roots()?})),
            "list_folders" => Ok(json!({"folders":catalog.folders()?})),
            "get_photo" => {
                let input: Photo = serde_json::from_value(args)?;
                Ok(serde_json::to_value(catalog.detail(input.id)?)?)
            }
            "get_metadata" => {
                let input: Photo = serde_json::from_value(args)?;
                let fields = catalog.photo_metadata(input.id, |source| {
                    crate::media::read_metadata(source, &|| self.stop.is_cancelled())
                })?;
                Ok(json!({"id":input.id,"metadata":fields}))
            }
            "get_metadata_facets" => {
                let input: Facets = serde_json::from_value(args)?;
                Ok(
                    json!({"facets":catalog.metadata_facets(&input.query, &input.field)?,"indexing_required":!catalog.metadata_candidates(&input.query,1)?.is_empty()}),
                )
            }
            "import_photos" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input { paths: Vec<PathBuf> }
                let input: Input = serde_json::from_value(args)?;
                ensure!(!input.paths.is_empty() && input.paths.len() <= 10000 && input.paths.iter().all(|p| p.is_absolute()), "Provide 1–10000 absolute photo paths");
                Ok(json!(catalog.import_photos(&input.paths)?))
            }
            "index_photo_colors" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input { #[serde(default)] after: i64 }
                let input: Input = serde_json::from_value(args)?;
                ensure!(input.after >= 0, "Invalid cursor");
                Ok(json!(self.state.library.index_colors(catalog, input.after)?))
            }
            "sync_develop_settings" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input { id: i64, expected_revision: i64, ids: Vec<i64>, fields: Vec<String> }
                let input: Input = serde_json::from_value(args)?;
                validate_ids(&input.ids, 10000)?;
                ensure!(!input.ids.contains(&input.id), "Source is also a target");
                let (source, revision) = settings(catalog, input.id)?;
                if revision != input.expected_revision {
                    return Err(anyhow::Error::new(openroom_catalog::DevelopRevisionConflict));
                }
                crate::workflow::sync_settings(catalog, &input.ids, &source, &input.fields)?;
                Ok(json!({"updated_ids":input.ids}))
            }
            "list_snapshots" => {
                let input: Photo = serde_json::from_value(args)?;
                Ok(json!({"snapshots":catalog.saved_recipes(Some(input.id))?}))
            }
            "save_snapshot" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input { id: i64, name: String }
                let input: Input = serde_json::from_value(args)?;
                let (recipe, revision) = settings(catalog, input.id)?;
                Ok(json!({"snapshot_id":catalog.store_recipe(Some(input.id), &input.name, &recipe.catalog_recipe()?)?, "revision":revision}))
            }
            "restore_snapshot" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input { id: i64, snapshot_id: i64, expected_revision: i64 }
                let input: Input = serde_json::from_value(args)?;
                let entry = catalog.saved_recipes(Some(input.id))?.into_iter().find(|r| r.id == input.snapshot_id).context("Snapshot not found for this photo")?;
                let recipe = Settings::for_edit(&entry.recipe)?.catalog_recipe()?;
                let rev = catalog.save_develop_steps(input.id, &[HistoryEdit {recipe, label: entry.name}], input.expected_revision)?;
                Ok(json!({"revision":rev, "updated_ids":[input.id]}))
            }
            "rename_recipe" | "rename_history" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input { id: i64, name: String, photo_id: Option<i64> }
                let input: Input = serde_json::from_value(args)?;
                if name == "rename_history" {
                    catalog.rename_history(input.photo_id.context("Missing photo_id")?, input.id, &input.name)?;
                } else { catalog.rename_saved_recipe(input.id, &input.name)?; }
                Ok(json!({"renamed":input.id}))
            }
            "delete_recipe" => {
                let input: Photo = serde_json::from_value(args)?;
                catalog.delete_saved_recipe(input.id)?;
                Ok(json!({"deleted":input.id}))
            }
            "add_root" => {
                let input: RootInput = serde_json::from_value(args)?;
                ensure!(input.path.is_absolute(), "Use an absolute folder path");
                Ok(serde_json::to_value(catalog.add_root(input.path)?)?)
            }
            "update_photo_attributes" => {
                let input: Attributes = serde_json::from_value(args)?;
                validate_ids(&input.ids, 10000)?;
                ensure!(
                    input.rating.is_some() || input.flag.is_some() || input.label.is_some(),
                    "Provide attributes to change"
                );
                catalog.set_attributes(
                    &input.ids,
                    input.rating,
                    input.flag,
                    input.label.as_deref(),
                )?;
                Ok(json!({"updated_ids":input.ids}))
            }
            "update_annotations" => {
                let input: Annotations = serde_json::from_value(args)?;
                validate_ids(&input.ids, 500)?;
                ensure!(
                    input.patch.tags.is_some()
                        || input.patch.rating.is_some()
                        || input.patch.memo.is_some(),
                    "Provide annotation fields to change"
                );
                catalog.patch_annotations(&input.ids, &input.patch)?;
                Ok(json!({"updated_ids":input.ids}))
            }
            "get_develop_settings" => {
                let input: Photo = serde_json::from_value(args)?;
                let (settings, revision) = settings(catalog, input.id)?;
                Ok(
                    json!({"catalog":self.state.db,"id":input.id,"settings":settings,"revision":revision,"defaults":Settings::default()}),
                )
            }
            "update_develop_settings" => {
                let input: Edit = serde_json::from_value(args)?;
                let (current, _) = settings(catalog, input.id)?;
                let updated = patched(&current, &input.patch)?;
                let revision = catalog.save_develop_steps(
                    input.id,
                    &[HistoryEdit {
                        recipe: updated.catalog_recipe()?,
                        label: "AIによる現像".into(),
                    }],
                    input.expected_revision,
                )?;
                Ok(json!({"updated_ids":[input.id],"revision":revision,"settings":updated}))
            }
            "list_develop_history" => {
                let input: HistoryInput = serde_json::from_value(args)?;
                catalog.require_photo(input.id)?;
                Ok(json!({"history":catalog.develop_history(input.id,input.before)?}))
            }
            "restore_develop_history" => {
                let input: Restore = serde_json::from_value(args)?;
                let restored: Settings =
                    serde_json::from_str(&catalog.history_recipe(input.id, input.history_id)?)?;
                let revision = catalog.save_develop_steps(
                    input.id,
                    &[HistoryEdit {
                        recipe: restored.catalog_recipe()?,
                        label: "AIによる履歴の復元".into(),
                    }],
                    input.expected_revision,
                )?;
                Ok(json!({"updated_ids":[input.id],"revision":revision,"settings":restored}))
            }
            "list_presets" => Ok(json!({"presets":catalog.saved_recipes(None)?})),
            "save_preset" => {
                let input: PresetInput = serde_json::from_value(args)?;
                patched(&Settings::default(), &input.patch)?;
                Ok(
                    json!({"preset_id":catalog.store_recipe(None,&input.name,&input.patch.to_string())?}),
                )
            }
            "apply_preset" => {
                let input: ApplyPreset = serde_json::from_value(args)?;
                let ids: Vec<_> = input.targets.iter().map(|target| target.id).collect();
                validate_ids(&ids, 500)?;
                let preset = catalog
                    .saved_recipes(None)?
                    .into_iter()
                    .find(|preset| preset.id == input.preset_id)
                    .context("Preset not found")?;
                let patch: Value = serde_json::from_str(&preset.recipe)?;
                let edits = input
                    .targets
                    .iter()
                    .map(|target| -> Result<_> {
                        let (current, revision) = settings(catalog, target.id)?;
                        if revision != target.expected_revision {
                            return Err(anyhow::Error::new(openroom_catalog::DevelopRevisionConflict)
                                .context(format!("Revision conflict for photo {}", target.id)));
                        }
                        let updated = patched(&current, &patch)?;
                        Ok((
                            target.id,
                            HistoryEdit {
                                recipe: updated.catalog_recipe()?,
                                label: format!("AIプリセット #{}", preset.id),
                            },
                            target.expected_revision,
                        ))
                    })
                    .collect::<Result<Vec<_>>>()?;
                catalog.save_develop_batch(&edits)?;
                Ok(json!({"updated_ids":ids}))
            }
            "preview_photo" => {
                let input: PreviewInput = serde_json::from_value(args)?;
                ensure!(
                    [384, 1600].contains(&input.bound),
                    "bound must be 384 or 1600"
                );
                let (mut settings, revision) = settings(catalog, input.id)?;
                if let Some(patch) = input.patch {
                    settings = patched(&settings, &patch)?;
                }
                let source = catalog.source_path(input.id)?;
                let temporary = tempfile::tempdir_in(&self.state.cache)?;
                let image = temporary.path().join("preview.jpg");
                let recipe = temporary.path().join("recipe.json");
                std::fs::write(&recipe, serde_json::to_vec(&settings)?)?;
                let info =
                    crate::develop::agent_preview(&source, &image, &recipe, input.bound, &|| {
                        self.stop.is_cancelled()
                    })?;
                let bytes = std::fs::read(image)?;
                Ok(
                    json!({"catalog":self.state.db,"id":input.id,"revision":revision,"info":info,"image_base64":base64::engine::general_purpose::STANDARD.encode(bytes)}),
                )
            }
            _ => bail!("Unknown operation: {name}"),
        }
    }
    async fn start_job(&self, name: &str, args: Value) -> Result<Value> {
        let operations = self.clone();
        let job = match name {
            "start_scan" => {
                let input: ScanInput = serde_json::from_value(args)?;
                let batch = self.state.library.batch.clone().try_lock_owned().context("Library previews are in progress")?;
                ensure!(
                    !self.state.scanning.swap(true, Ordering::SeqCst),
                    "A folder scan is already running"
                );
                let scan_guard = BusyGuard(self.state.scanning.clone());
                self.state.library.batch_cancel.store(false, Ordering::SeqCst);
                self.jobs
                    .start_with_batch("scan", self.app.clone(), Some(batch), move |cancel, id| {
                        // GUI cancellation and server shutdown stop this scan as well.
                        let mut preview_state = (*operations.state).clone();
                        preview_state.cancel = operations.state.library.batch_cancel.clone();
                        let shared_cancel = preview_state.cancel.clone();
                        let progress = |progress: &openroom_catalog::ScanReport| {
                            if cancel.load(Ordering::SeqCst) || operations.stop.is_cancelled() {
                                shared_cancel.store(true, Ordering::SeqCst);
                            }
                            operations
                                .jobs
                                .progress(&id, json!(progress), operations.app.as_ref());
                        };
                        let report = operations.state.with_catalog(|catalog| match input.root_id {
                            Some(root_id) => catalog.scan_root(root_id, &shared_cancel, progress),
                            None => catalog.scan(&shared_cancel, progress),
                        })?;
                        drop(scan_guard);
                        let previews = if report.cancelled {
                            crate::library_previews::Progress::default()
                        } else {
                            crate::library_previews::prepare_import(&preview_state, input.root_id, |preview| {
                                if cancel.load(Ordering::SeqCst) || operations.stop.is_cancelled() {
                                    shared_cancel.store(true, Ordering::SeqCst);
                                }
                                operations.jobs.progress(&id, json!({"previews": preview}), operations.app.as_ref());
                            })?
                        };
                        if report.cancelled || previews.cancelled {
                            cancel.store(true, Ordering::SeqCst);
                        }
                        Ok(json!(crate::ImportReport { scan: report, previews }))
                    })?
            }
            "start_denoise" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Input { id: i64, strength: Option<u8> }
                let input: Input = serde_json::from_value(args)?;
                let strength = input.strength.unwrap_or(100);
                ensure!(crate::ai_denoise::SUPPORTED && strength <= 100, "Unsupported denoise request");
                self.jobs.start("denoise", self.app.clone(), move |cancel, _| {
                    let (recipe, revision) = operations.state.with_catalog(|catalog| settings(catalog, input.id))?;
                    let token = format!("mcp-{:032x}", rand::random::<u128>());
                    let trial = crate::ai_denoise::TrialRequest {
                        id: input.id, token: token.clone(), previous_token: None, strength, settings: recipe,
                    };
                    let comparison = crate::ai_denoise::preview_trial(&operations.state, &operations.denoise, trial, cancel)?;
                    Ok(json!({"token":token,"id":input.id,"revision":revision,"metrics":comparison.metrics}))
                })?
            }
            "start_metadata_index" => {
                let input: QueryInput = serde_json::from_value(args)?;
                self.jobs
                    .start("metadata", self.app.clone(), move |cancel, id| {
                        let cancelled = || cancel.load(Ordering::SeqCst) || operations.stop.is_cancelled();
                        let mut index = crate::library::IndexProgress::default();
                        let mut errors = Vec::new();
                        operations.state.with_catalog(|catalog| {
                            loop {
                                index.read_batch(catalog, &input.query, &cancelled, |processed, error| {
                                    if let Some(message) = error { errors.push(message); }
                                    operations.jobs.progress(
                                        &id, json!({"processed":processed,"failed":errors.len()}), operations.app.as_ref(),
                                    );
                                })?;
                                if !index.remaining { break; }
                            }
                            Ok(json!({"processed":index.processed,"errors":errors}))
                        })
                    })?
            }
            "start_export" => {
                let input: crate::batch_export::ExportBatch = serde_json::from_value(args)?;
                validate_ids(&input.ids, 10000)?;
                input.validate()?;
                let db = self.state.db.clone();
                let plan = tokio::task::spawn_blocking(move || openroom_catalog::ExportPlan::open(db)).await??;
                ensure!(!self.stop.is_cancelled(), "MCP server is stopped");
                self.jobs.start("export", self.app.clone(), move |cancel, id| {
                    let cancelled = || cancel.load(Ordering::SeqCst) || operations.stop.is_cancelled();
                    let total = input.ids.len();
                    let mut files = Vec::new();
                    let mut errors = Vec::new();
                    input.run(plan, &cancelled, |photo_id, result| {
                        match result {
                            Ok(destination) => files.push(destination),
                            Err(error) => errors.push(json!({"id":photo_id,"error":format!("{error:#}")})),
                        }
                        operations.jobs.progress(
                            &id, json!({"completed":files.len(),"failed":errors.len(),"total":total}), operations.app.as_ref(),
                        );
                    })?;
                    Ok(json!({"files":files,"errors":errors,"total":total}))
                })?
            }
            _ => unreachable!(),
        };
        Ok(json!(job))
    }
}
struct BusyGuard(Arc<AtomicBool>);
impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}
