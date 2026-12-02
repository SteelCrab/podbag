//! Training modules, practice sessions and the desktop tutorial.

pub use podbag::dashboard::training::{
    LessonRecord, open_training_guide, practice_volumes, volume_tools_lab,
};
pub use podbag::volume_lesson::course::inspect_command_kind;

/// A tutorial lab step by its name (`status`, `start`, `create`, …).
pub fn lab_action(name: &str) -> Result<podbag::dashboard::lab::Action, String> {
    serde_json::from_value(serde_json::Value::String(name.to_string()))
        .map_err(|_| format!("Unknown lab action {name}."))
}

/// Where the JSON lesson is kept, next to `settings.json`.
pub fn lesson_file(config_dir: &std::path::Path) -> std::path::PathBuf {
    config_dir.join("tutorial-volume-api.json")
}

/// The JSON lesson saved in `file`, if it can be read.
pub fn read_lesson(file: &std::path::Path) -> Option<serde_json::Value> {
    let bytes = std::fs::read(file).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Save the JSON lesson to `file`, or remove it.
pub fn write_lesson(
    file: &std::path::Path,
    lesson: Option<&serde_json::Value>,
) -> Result<(), String> {
    let Some(lesson) = lesson else {
        return match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        };
    };
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_vec(lesson).map_err(|e| e.to_string())?;
    std::fs::write(file, json).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lab_actions_are_named_as_the_window_names_them() {
        assert!(lab_action("request").is_ok());
        assert_eq!(
            lab_action("explode").err().as_deref(),
            Some("Unknown lab action explode.")
        );
    }

    #[test]
    fn the_json_lesson_is_saved_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let file = lesson_file(dir.path());
        assert!(read_lesson(&file).is_none());
        let lesson = serde_json::json!({ "pack": { "format": "x" }, "complete": false });
        write_lesson(&file, Some(&lesson)).unwrap();
        assert_eq!(read_lesson(&file), Some(lesson));
        write_lesson(&file, None).unwrap();
        write_lesson(&file, None).unwrap();
        assert!(read_lesson(&file).is_none());
    }
}
