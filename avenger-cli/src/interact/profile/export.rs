//! Stream frame samples to a temporary file. Only completed playback may publish it.
use super::{budget, clock_source, Host, Options, Sample};
use anyhow::{ensure, Context, Result};
use datafusion::{
    arrow::{
        array::{ArrayRef, BooleanArray, Float64Array, Int64Array},
        record_batch::RecordBatch,
    },
    parquet::{
        arrow::ArrowWriter,
        file::{metadata::KeyValue, properties::WriterProperties},
    },
};
use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::Arc,
};
use tempfile::{NamedTempFile, TempPath};

const BATCH: usize = 4096;

fn destination(path: &Path) -> Result<PathBuf> {
    let parent = path.parent().context("expected a file name")?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    Ok(parent
        .canonicalize()?
        .join(path.file_name().context("expected a file name")?))
}

pub(crate) fn validate(options: &Options) -> Result<Option<PathBuf>> {
    if let Some(path) = &options.profile_out {
        // A shot must use an image extension. A profile must end in
        // .parquet. persist_noclobber also handles aliases at publication.
        let local = path.to_string_lossy().to_ascii_lowercase();
        ensure!(
            local.ends_with(".parquet")
                && path.extension().is_some()
                && !local.contains("://")
                && !local.starts_with("file:"),
            "--profile-out requires a local .parquet file"
        );
        let dest = destination(path)
            .with_context(|| format!("invalid profile path {}", path.display()))?;
        ensure!(
            dest.parent().is_some_and(Path::is_dir),
            "profile parent must be a directory"
        );
        ensure!(
            !dest.try_exists()? && !dest.is_symlink(),
            "profile destination already exists: {}",
            path.display()
        );
        if let Some(video) = options.video.record.as_deref() {
            ensure!(
                destination(video)
                    .with_context(|| format!("invalid recording path {}", video.display()))?
                    != dest,
                "--record and --profile-out need separate files"
            );
        }
        return Ok(Some(dest));
    }
    Ok(None)
}

pub(crate) struct Export {
    writer: ArrowWriter<File>,
    temporary: TempPath,
    rows: Vec<Sample>,
    fps: u32,
}

impl Export {
    pub(crate) fn open(options: &Options, host: &Host, path: &Path) -> Result<Self> {
        let (file, temporary) =
            NamedTempFile::new_in(path.parent().context("missing profile parent")?)?.into_parts();
        let backend = if !options.profile_render {
            "off"
        } else if options.wgpu {
            "wgpu"
        } else {
            "cpu"
        };
        let meta = vec![
            KeyValue::new("render".into(), backend.to_string()),
            KeyValue::new(
                "profile_scale".into(),
                options
                    .profile_render
                    .then(|| options.profile_scale.to_string()),
            ),
            KeyValue::new("time_unit".into(), "ns".to_string()),
            KeyValue::new("cpu_clock".into(), clock_source().to_owned()),
            KeyValue::new("fps".into(), options.fps.to_string()),
            KeyValue::new("input_chart".into(), (host.input + 1).to_string()),
            KeyValue::new(
                "recording".into(),
                options.video.record.is_some().to_string(),
            ),
        ];
        let properties = WriterProperties::builder()
            .set_max_row_group_row_count(Some(65_536))
            .set_key_value_metadata(Some(meta))
            .build();
        let writer =
            ArrowWriter::try_new(file, batch(&[], options.fps)?.schema(), Some(properties))?;
        Ok(Self {
            writer,
            temporary,
            rows: Vec::with_capacity(BATCH),
            fps: options.fps,
        })
    }

    pub(super) fn append(&mut self, s: Sample) -> Result<()> {
        self.rows.push(s);
        if self.rows.len() == BATCH {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if !self.rows.is_empty() {
            self.writer.write(&batch(&self.rows, self.fps)?)?;
            self.rows.clear();
        }
        Ok(())
    }

    pub(crate) fn finish(mut self, frames: u64) -> Result<TempPath> {
        self.flush()?;
        let footer = self.writer.close()?;
        ensure!(
            footer.file_metadata().num_rows() == i64::try_from(frames)?,
            "incomplete frame profile"
        );
        Ok(self.temporary)
    }
}

// Derive the schema from the same declarations for empty and full batches.
// Nullable fields remain nullable even when every value in a batch is present.
fn batch(rows: &[Sample], fps: u32) -> Result<RecordBatch> {
    let mut columns: Vec<(&str, ArrayRef, bool)> = Vec::new();
    let ints = |value: fn(&Sample) -> u64| -> Result<ArrayRef> {
        let values = rows
            .iter()
            .map(|s| i64::try_from(value(s)))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Arc::new(Int64Array::from(values)))
    };
    let optional = |value: fn(&Sample) -> Option<u64>| -> Result<ArrayRef> {
        let values = rows
            .iter()
            .map(|s| value(s).map(i64::try_from).transpose())
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Arc::new(Int64Array::from(values)))
    };
    columns.extend([
        ("frame", ints(|s| s.frame)?, false),
        ("line", ints(|s| s.line as u64)?, false),
        ("step_frame", ints(|s| s.step_frame)?, false),
        (
            "fps",
            Arc::new(Int64Array::from(vec![i64::from(fps); rows.len()])) as ArrayRef,
            false,
        ),
        (
            "virtual_ns",
            Arc::new(Int64Array::from_iter_values(
                rows.iter().map(|s| s.virtual_ns),
            )) as ArrayRef,
            false,
        ),
        ("wall_ns", ints(Sample::wall)?, false),
        ("input_ns", ints(|s| s.input)?, false),
        ("update_ns", ints(|s| s.update)?, false),
        ("results_ns", ints(|s| s.results)?, false),
        ("prepare_ns", ints(|s| s.prepare)?, false),
        ("cpu_ns", optional(|s| s.cpu)?, true),
        ("reporting_ns", ints(|s| s.reporting)?, false),
        ("recording_ns", optional(|s| s.recording)?, true),
        ("input_rows", ints(|s| s.input_rows as u64)?, false),
        ("event_rows", ints(|s| s.event_rows as u64)?, false),
        ("charts_changed", ints(|s| s.charts_changed as u64)?, false),
        ("video_samples", optional(|s| s.video_samples)?, true),
        (
            "over_budget",
            Arc::new(BooleanArray::from_iter(
                rows.iter().map(|s| Some(budget(s.wall(), fps, 1))),
            )) as ArrayRef,
            false,
        ),
    ]);
    let flags = |value: fn(&Sample) -> Option<bool>| -> ArrayRef {
        Arc::new(BooleanArray::from_iter(rows.iter().map(value)))
    };
    columns.extend([
        ("render_ns", optional(|s| Some(s.draw?.wall))?, true),
        ("render_cpu_ns", optional(|s| s.draw?.cpu)?, true),
        ("submit_ns", optional(|s| s.draw?.submit())?, true),
        ("wait_ns", optional(|s| s.draw?.wait)?, true),
        (
            "update_render_ns",
            optional(|s| s.draw.map(|_| s.total()))?,
            true,
        ),
        (
            "pixel_width",
            optional(|s| Some(u64::from(s.draw?.dimensions.to_physical_width())))?,
            true,
        ),
        (
            "pixel_height",
            optional(|s| Some(u64::from(s.draw?.dimensions.to_physical_height())))?,
            true,
        ),
        (
            "texture_upload_bytes",
            optional(|s| Some(s.draw?.stats?.texture_upload_bytes))?,
            true,
        ),
        (
            "texture_bytes",
            optional(|s| Some(s.draw?.stats?.texture_bytes))?,
            true,
        ),
        (
            "scale",
            Arc::new(Float64Array::from_iter(
                rows.iter()
                    .map(|s| Some(f64::from(s.draw?.dimensions.scale))),
            )) as ArrayRef,
            true,
        ),
        ("target_changed", flags(|s| Some(s.draw?.changed)), true),
        ("installed", flags(|s| Some(s.draw?.stats?.installed)), true),
        ("prepared", flags(|s| Some(s.draw?.stats?.prepared)), true),
    ]);
    Ok(RecordBatch::try_from_iter_with_nullable(columns)?)
}
