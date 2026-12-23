use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::usecase::port::LogExporter;

#[derive(Debug, Default)]
enum ExportTarget {
    #[default]
    DefaultDir,
    Dir(PathBuf),
    File(PathBuf),
}

#[derive(Debug, Default)]
pub struct FileLogExporter {
    target: ExportTarget,
}

impl FileLogExporter {
    pub fn with_path(path: PathBuf) -> Self {
        Self {
            target: ExportTarget::File(path),
        }
    }

    pub fn in_dir(dir: PathBuf) -> Self {
        Self {
            target: ExportTarget::Dir(dir),
        }
    }
}

impl LogExporter for FileLogExporter {
    fn export_jsonl(&self, content: &str) -> Result<String, String> {
        let path = match &self.target {
            ExportTarget::File(path) => {
                export_jsonl_to_path(path, content)?;
                path.clone()
            }
            ExportTarget::Dir(dir) => write_unique_export_in_dir(dir, content)?,
            ExportTarget::DefaultDir => {
                let dir = std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir());
                write_unique_export_in_dir(&dir, content)?
            }
        };
        Ok(path.display().to_string())
    }
}

/// Write raw JSONL lines to disk verbatim.
pub fn export_jsonl_to_path(path: &Path, content: &str) -> Result<(), String> {
    std::fs::write(path, content)
        .map_err(|err| format!("Failed to export to {}: {}", path.display(), err))
}

/// Build a millisecond-timestamped export path inside the current working directory.
pub fn default_export_path() -> PathBuf {
    let dir = std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir());
    unique_export_path_in(&dir)
}

fn timestamp_stem() -> String {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = duration.as_secs();
    let millis = duration.subsec_millis();
    format!("jsonl-lens-export-{secs}-{millis:03}")
}

fn unique_export_path_in(dir: &Path) -> PathBuf {
    let stem = timestamp_stem();
    let first = dir.join(format!("{stem}.jsonl"));
    if !first.exists() {
        return first;
    }
    let mut suffix = 1usize;
    loop {
        let candidate = dir.join(format!("{stem}-{suffix}.jsonl"));
        if !candidate.exists() {
            return candidate;
        }
        suffix += 1;
    }
}

fn write_unique_export_in_dir(dir: &Path, content: &str) -> Result<PathBuf, String> {
    let stem = timestamp_stem();
    let mut suffix = 0usize;
    loop {
        let filename = if suffix == 0 {
            format!("{stem}.jsonl")
        } else {
            format!("{stem}-{suffix}.jsonl")
        };
        let path = dir.join(filename);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                file.write_all(content.as_bytes())
                    .map_err(|err| format!("Failed to export to {}: {}", path.display(), err))?;
                return Ok(path);
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                suffix += 1;
            }
            Err(err) => {
                return Err(format!("Failed to export to {}: {}", path.display(), err));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::FileLogExporter;
    use crate::test_util::TempDirGuard;
    use crate::usecase::port::LogExporter;

    #[test]
    fn consecutive_default_exports_in_same_dir_create_distinct_files() {
        let dir = TempDirGuard::unique("jsonl_lens_export_unique");
        let exporter = FileLogExporter::in_dir(dir.path().to_path_buf());

        let first = PathBuf::from(exporter.export_jsonl("{\"n\":1}\n").unwrap());
        let second = PathBuf::from(exporter.export_jsonl("{\"n\":2}\n").unwrap());

        assert_ne!(first, second);
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "{\"n\":1}\n");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "{\"n\":2}\n");
    }
}
