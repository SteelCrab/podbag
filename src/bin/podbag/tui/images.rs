//! Inspect repository references and Podbag's image file and layer reports.
use super::app::Row;
use super::dialog::{Error, Result, Screen};
use super::preferences::Appearance;
use podbag::client::{Client, ImageSummary, Target, short_id};
use podbag::image::human_size;
use podbag::store::files::{FileChange, FileLayer, ImageFile, ImageFiles, LayerChanges};

pub(super) fn reference_summary(image: &ImageSummary, query: &str) -> String {
    // A search can also match another column, such as size or creation time.
    let query = if image
        .repo_tags
        .iter()
        .chain(&image.repo_digests)
        .any(|reference| reference.to_lowercase().contains(query))
    {
        query
    } else {
        ""
    };
    let mut parts = Vec::new();
    for (name, versions) in image.repositories(query) {
        if versions.tags.is_empty() && versions.digests.is_empty() {
            parts.push(name.to_owned());
        }
        if !versions.tags.is_empty() {
            let tags = versions.tags.into_iter().collect::<Vec<_>>().join(", ");
            parts.push(format!("{name}:{tags}"));
        }
        parts.extend(
            versions
                .digests
                .into_iter()
                .map(|digest| format!("{name}@{digest}")),
        );
    }
    parts.join(" · ")
}

pub(super) fn compression(look: &Appearance, image: &ImageSummary) -> Option<String> {
    let (stored, original, percent) = image.podbag_compression?.saved()?;
    let stored = look
        .text("compression.stored")
        .replace("{size}", &human_size(stored))
        .replace("{before}", &human_size(original));
    let savings = look
        .text("compression.smaller")
        .replace("{percent}", &format!("{percent}%"));
    Some(format!("{stored} · {savings}"))
}

pub fn browse(ui: &mut Screen, target: &Target, selected: Option<&Row>) -> Result<()> {
    let client = Client::new(target.endpoint.clone());
    let images = ui.work(&ui.t("nav.images"), |_| {
        client.images().map_err(|e| e.message)
    })?;
    if images.is_empty() {
        return ui.message(&ui.t("nav.images"), &ui.t("empty.images.title"));
    }
    let image = match selected {
        Some(row) => images
            .iter()
            .find(|i| i.id == row.id || i.repo_tags.contains(&row.id))
            .ok_or_else(|| Error::Failed("analysis.error.imageUnavailable".into()))?,
        None => {
            let rows = images
                .iter()
                .map(|image| format!("{} · {}", reference_summary(image, ""), short_id(&image.id)))
                .collect::<Vec<_>>();
            &images[ui.pick(&ui.t("run.image"), &rows)?]
        }
    };
    let version = ui.work(&ui.t("nav.images"), |_| match client.version() {
        Ok(version) => Ok(version),
        Err(e) if e.unsupported() => Ok(serde_json::Value::Null),
        Err(e) => Err(e.message),
    })?;
    let supports_layers = version["PodbagImageLayerChanges"].as_bool() == Some(true);
    let mut tabs = vec!["image.references"];
    if version["PodbagImageFiles"].as_bool() == Some(true) {
        tabs.push("detail.files");
    }
    if supports_layers {
        tabs.push("detail.layers");
    }
    let rows = tabs.iter().map(|k| ui.t(k)).collect::<Vec<_>>();
    let mut title = format!("{}\n{}", image.name(), image.id);
    if let Some(sizes) = compression(ui.look, image) {
        title.push_str(&format!("\n{sizes}"));
    }
    loop {
        let index = ui.pick(&title, &rows)?;
        let result = match tabs[index] {
            "detail.files" => files(ui, &client, &image.id, supports_layers),
            "detail.layers" => layers(ui, &client, &image.id),
            _ => references(ui, image),
        };
        match result {
            Ok(()) | Err(Error::Back) => {}
            Err(Error::Failed(e)) => ui.message(&ui.t("error.title"), &ui.t(&e))?,
            Err(e) => return Err(e),
        }
    }
}

// Esc closes the innermost view and returns to the list that opened it.
fn return_to_list(result: Result<()>) -> Result<()> {
    match result {
        Err(Error::Back) => Ok(()),
        other => other,
    }
}

fn references(ui: &mut Screen, image: &ImageSummary) -> Result<()> {
    let mut rows = Vec::new();
    for (name, versions) in image.repositories("") {
        if versions.tags.is_empty() && versions.digests.is_empty() {
            rows.push(name.to_string());
        }
        rows.extend(versions.tags.into_iter().map(|tag| format!("{name}:{tag}")));
        rows.extend(
            versions
                .digests
                .into_iter()
                .map(|digest| format!("{name}@{digest}")),
        );
    }
    let title = ui.t("image.references");
    loop {
        let index = ui.pick(&title, &rows)?;
        return_to_list(ui.message(&title, &rows[index]))?;
    }
}

fn layer_number(ui: &Screen, key: &str, index: usize, total: usize) -> String {
    ui.t(key)
        .replace("{n}", &(index + 1).to_string())
        .replace("{total}", &total.to_string())
}

fn layer_info(ui: &Screen, layer: &FileLayer) -> String {
    let mut text = format!("Diff ID: {}", layer.diff_id);
    if !layer.created_by.is_empty() {
        text.push_str(&format!(
            "\n{}: {}",
            ui.t("files.buildCommand"),
            layer.created_by
        ));
    }
    text
}

fn file_info(ui: &Screen, report: &ImageFiles, file: &ImageFile) -> String {
    let mut lines = vec![
        file.path.clone(),
        format!("{}: {}", ui.t("col.size"), human_size(file.size)),
    ];
    if let Some(owners) = report.owner_groups.get(file.owners) {
        lines.push(if owners.len() == 1 {
            ui.t("files.only")
        } else {
            ui.t("files.owners")
                .replace("{n}", &owners.len().to_string())
        });
        for owner in owners.iter().filter_map(|&index| report.images.get(index)) {
            lines.push(if owner.names.is_empty() {
                owner.digest.clone()
            } else {
                owner.names.join(", ")
            });
        }
    }
    if let Some(layer) = report.layers.get(file.layer) {
        lines.push(layer_number(
            ui,
            "files.sourceLayer",
            file.layer,
            report.layers.len(),
        ));
        lines.push(layer_info(ui, layer));
    }
    lines.join("\n")
}

fn load_layers(ui: &mut Screen, client: &Client, id: &str) -> Result<Vec<LayerChanges>> {
    ui.work(&ui.t("layers.loading"), |_| {
        client.image_layer_changes(id).map_err(|e| e.message)
    })
}

fn file_details(
    ui: &mut Screen,
    client: &Client,
    id: &str,
    report: &ImageFiles,
    file: &ImageFile,
    supports_layers: bool,
) -> Result<()> {
    let info = file_info(ui, report, file);
    let Some(source) = report.layers.get(file.layer).filter(|_| supports_layers) else {
        return ui.message(&ui.t("files.selected"), &info);
    };
    let rows = [
        ui.t("files.selected"),
        layer_number(ui, "files.sourceLayer", file.layer, report.layers.len()),
    ];
    loop {
        let result = if ui.pick(&info, &rows)? == 0 {
            ui.message(&ui.t("files.selected"), &info)
        } else {
            let layers = load_layers(ui, client, id)?;
            // A repeated diff ID can occur at more than one position in the image.
            let layer = layers
                .get(file.layer)
                .filter(|l| l.layer.diff_id == source.diff_id)
                .ok_or_else(|| Error::Failed("image.sourceUnavailable".into()))?;
            layer_details(ui, file.layer, layers.len(), layer)
        };
        return_to_list(result)?;
    }
}

fn files(ui: &mut Screen, client: &Client, id: &str, supports_layers: bool) -> Result<()> {
    loop {
        let report = ui.work(&ui.t("files.loading"), |_| {
            client.image_files(id).map_err(|e| e.message)
        })?;
        let title = ui
            .t("files.summary")
            .replace("{n}", &report.files.len().to_string())
            .replace("{total}", &human_size(report.total_bytes))
            .replace("{shared}", &human_size(report.shared_bytes));
        if report.files.is_empty() {
            return ui.message(&title, &ui.t("files.empty"));
        }
        let mut rows = report
            .files
            .iter()
            .map(|f| format!("{} · {}", f.path, human_size(f.size)))
            .collect::<Vec<_>>();
        rows.push(ui.t("action.refresh"));
        loop {
            let i = ui.pick(&title, &rows)?;
            let Some(file) = report.files.get(i) else {
                break;
            };
            return_to_list(file_details(ui, client, id, &report, file, supports_layers))?;
        }
    }
}

fn layers(ui: &mut Screen, client: &Client, id: &str) -> Result<()> {
    loop {
        let report = load_layers(ui, client, id)?;
        if report.is_empty() {
            return ui.message(&ui.t("detail.layers"), &ui.t("layers.none"));
        }
        let mut rows = report
            .iter()
            .enumerate()
            .map(|(i, l)| {
                format!(
                    "{} {} · {} · {}",
                    ui.t("layers.layer"),
                    i + 1,
                    l.layer.created_by,
                    l.layer.diff_id
                )
            })
            .collect::<Vec<_>>();
        rows.push(ui.t("action.refresh"));
        loop {
            let i = ui.pick(&ui.t("detail.layers"), &rows)?;
            let Some(layer) = report.get(i) else {
                break;
            };
            return_to_list(layer_details(ui, i, report.len(), layer))?;
        }
    }
}

fn layer_details(ui: &mut Screen, index: usize, total: usize, layer: &LayerChanges) -> Result<()> {
    let title = layer_number(ui, "layers.selected", index, total);
    let info = layer_info(ui, &layer.layer);
    if layer.files.is_empty() {
        return ui.message(&title, &format!("{info}\n{}", ui.t("layers.empty")));
    }
    let heading = format!("{title}\n{info}");
    let mut rows = vec![ui.t("detail.info")];
    rows.extend(layer.files.iter().map(|file| {
        let change = match file.change {
            FileChange::Added => "layers.added",
            FileChange::Modified => "layers.modified",
        };
        format!("{} · {}", ui.t(change), file.path)
    }));
    loop {
        let i = ui.pick(&heading, &rows)?;
        return_to_list(ui.message(&title, if i == 0 { &info } else { &rows[i] }))?;
    }
}
