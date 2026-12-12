use std::path::PathBuf;

use serde_json::{Map, Value};

/// The metadata fields written by `createImageCache`, in its order.
pub const FIELDS: [&str; 34] = [
    "FilterName",
    "ExposureStart",
    "Duration",
    "CameraTemp",
    "ADUStDev",
    "ADUMean",
    "ADUMedian",
    "ADUMin",
    "ADUMax",
    "DetectedStars",
    "HFR",
    "FWHM",
    "Eccentricity",
    "GuidingRMSArcSec",
    "GuidingRMSRAArcSec",
    "GuidingRMSDECArcSec",
    "FocuserPosition",
    "RotatorPosition",
    "PierSide",
    "Telescope",
    // Unique alias of the telescope (scope) that took the frame.
    "Alias",
    "SiteLat",
    "SiteLong",
    "Object",
    "ObjectRA",
    "ObjectDEC",
    "ObjectROT",
    "SolvedRA",
    "SolvedDEC",
    "SolvedRotation",
    "CloudCover",
    "SunAngle",
    "MoonAngle",
    "Mpsas",
];
pub const COLUMNS: [&str; 14] = [
    "Object",
    "FilterName",
    "Duration",
    "DetectedStars",
    "HFR",
    "FWHM",
    "Eccentricity",
    "ADUMean",
    "MoonAngle",
    "SolvedRA",
    "SolvedDEC",
    "SolvedRotation",
    "own-status",
    "other-reviewer-status",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Decision {
    #[default]
    New,
    Kept,
    Discarded,
}

impl Decision {
    pub fn from_record(record: &Value) -> Self {
        if record.get("status").and_then(Value::as_str) == Some("\u{2714}") {
            Self::Kept
        } else {
            Self::Discarded
        }
    }

    pub fn symbol(self) -> &'static str {
        match self {
            Self::New => "",
            Self::Kept => "\u{2714}",
            Self::Discarded => "\u{2718}",
        }
    }

    pub fn aggregate(self, other: Self) -> Self {
        match (self, other) {
            (Self::Discarded, _) | (_, Self::Discarded) => Self::Discarded,
            (Self::Kept, _) | (_, Self::Kept) => Self::Kept,
            _ => Self::New,
        }
    }
}

/// How a preview is turned before display.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Orientation {
    #[default]
    Normal,
    /// Frames taken on the east side of the pier are shown rotated by 180°.
    Rotated180,
}

#[derive(Clone, Debug)]
pub struct Frame {
    pub path: PathBuf,
    pub metadata: Map<String, Value>,
    pub key: Option<String>,
    pub own: Decision,
    pub others: Decision,
    pub writable: bool,
    /// The FITS original of this preview, known only when the target was opened
    /// from its FITS folder with Open... (see `cache::link_originals`).
    pub original: Option<PathBuf>,
}

impl Frame {
    pub fn text(&self, field: &str) -> String {
        self.metadata
            .get(field)
            .map(display_value)
            .unwrap_or_default()
    }

    pub fn number(&self, field: &str) -> Option<f64> {
        self.metadata.get(field).and_then(|v| {
            v.as_f64()
                .or_else(|| v.as_str()?.parse().ok())
                .filter(|v| v.is_finite())
        })
    }

    pub fn orientation(&self) -> Orientation {
        if self.text("PierSide").trim().eq_ignore_ascii_case("east") {
            Orientation::Rotated180
        } else {
            Orientation::Normal
        }
    }

    pub fn column(&self, index: usize) -> String {
        match index {
            12 => self.own.symbol().into(),
            13 => self.others.symbol().into(),
            _ => self.text(COLUMNS[index]),
        }
    }
}

pub fn display_value(value: &Value) -> String {
    match value {
        Value::String(s) if !s.trim().is_empty() => {
            if matches!(
                s.to_ascii_lowercase().as_str(),
                "nan" | "inf" | "-inf" | "infinity"
            ) {
                String::new()
            } else {
                s.clone()
            }
        }
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

pub fn status_key(metadata: &Map<String, Value>) -> Option<String> {
    let parts: Option<Vec<&str>> = ["Object", "FilterName", "ExposureStart"]
        .iter()
        .map(|key| {
            metadata
                .get(*key)?
                .as_str()
                .filter(|s| !s.trim().is_empty())
        })
        .collect();
    parts.map(|p| p.join(" "))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    New,
    Discarded,
    NotDiscarded,
    Others,
}

impl Filter {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::New,
        Self::Discarded,
        Self::NotDiscarded,
        Self::Others,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::New => "New",
            Self::Discarded => "Discarded",
            Self::NotDiscarded => "Not discarded",
            Self::Others => "Discarded by others",
        }
    }

    pub fn matches(self, frame: &Frame) -> bool {
        match self {
            Self::All => true,
            Self::New => frame.own == Decision::New,
            Self::Discarded => frame.own == Decision::Discarded,
            Self::NotDiscarded => frame.own != Decision::Discarded,
            Self::Others => frame.others == Decision::Discarded,
        }
    }
}

/// One line of the frame statistics: frames of one filter and exposure time.
#[derive(Clone, Debug, PartialEq)]
pub struct OverviewRow {
    pub filter: String,
    /// Numeric `Duration` in seconds; `None` when missing or not a number.
    pub duration: Option<f64>,
    /// Frames of this group not discarded by the current user.
    pub count: usize,
}

impl OverviewRow {
    /// Duration for display, without a trailing `.0` for whole seconds.
    pub fn duration_text(&self) -> String {
        match self.duration {
            Some(seconds) if seconds.fract() == 0.0 && seconds.abs() < 1e15 => {
                format!("{}s", seconds as i64)
            }
            Some(seconds) => format!("{seconds}s"),
            None => String::new(),
        }
    }
}

/// Total exposure time of `rows` in seconds: duration × frame count, summed over
/// all filters. Rows without a numeric duration add nothing.
pub fn integration_seconds(rows: &[OverviewRow]) -> f64 {
    rows.iter()
        .filter_map(|row| row.duration.map(|seconds| seconds * row.count as f64))
        .sum()
}

/// `seconds` as hours and minutes, `hh:mm`, rounded to the nearest minute.
/// Hours are not wrapped at 24.
pub fn hours_minutes(seconds: f64) -> String {
    let minutes = (seconds.max(0.0) / 60.0).round() as u64;
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

/// Groups `frames` by `FilterName` and numeric `Duration` and counts those not
/// discarded by the current user. Groups whose frames are all discarded stay
/// listed with a count of 0. Rows are sorted by filter, then numerically by duration.
pub fn overview(frames: &[Frame]) -> Vec<OverviewRow> {
    overview_by(frames, |frame| frame.own != Decision::Discarded)
}

/// Like [`overview`], counting the frames for which `counted` is true. Every
/// group of `frames` is listed, with 0 when none of its frames counts.
pub fn overview_by(frames: &[Frame], counted: impl Fn(&Frame) -> bool) -> Vec<OverviewRow> {
    let mut rows: Vec<OverviewRow> = vec![];
    for frame in frames {
        let filter = frame.text("FilterName");
        let duration = frame.number("Duration");
        let counted = usize::from(counted(frame));
        match rows
            .iter_mut()
            .find(|row| row.filter == filter && row.duration == duration)
        {
            Some(row) => row.count += counted,
            None => rows.push(OverviewRow {
                filter,
                duration,
                count: counted,
            }),
        }
    }
    rows.sort_by(|a, b| {
        a.filter
            .cmp(&b.filter)
            .then_with(|| match (a.duration, b.duration) {
                (Some(a), Some(b)) => a.total_cmp(&b),
                (a, b) => b.is_some().cmp(&a.is_some()),
            })
    });
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_keys_preserve_source_time_and_zero_is_not_missing() {
        let data = json!({"Object":"Abell 31","FilterName":"Oiii",
            "ExposureStart":"2026-12-01 01:47:48","Duration":0});
        let map = data.as_object().unwrap();
        assert_eq!(
            status_key(map).unwrap(),
            "Abell 31 Oiii 2026-12-01 01:47:48"
        );
        assert_eq!(display_value(&map["Duration"]), "0");
        assert_eq!(display_value(&Value::Null), "");
        assert_eq!(FIELDS.len(), 34);
        assert_eq!(FIELDS[19..21], ["Telescope", "Alias"]);
        let stat = |filter: &str, duration: Value, own: Decision| Frame {
            path: PathBuf::from("a.jpg"),
            metadata: json!({ "FilterName": filter, "Duration": duration })
                .as_object()
                .unwrap()
                .clone(),
            key: None,
            own,
            others: Decision::Discarded,
            writable: true,
            original: None,
        };
        let mut frames = vec![
            stat("Ha", json!(600.0), Decision::Kept),
            stat("Ha", json!(60), Decision::New),
            stat("Ha", json!("600"), Decision::Discarded),
            stat("Ha", json!(600), Decision::New),
            stat("B", json!(180.0), Decision::Discarded),
            stat("Ha", Value::Null, Decision::New),
        ];
        let rows = |frames: &[Frame]| -> Vec<(String, String, usize)> {
            overview(frames)
                .iter()
                .map(|r| (r.filter.clone(), r.duration_text(), r.count))
                .collect()
        };
        let owned = |v: &[(&str, &str, usize)]| -> Vec<(String, String, usize)> {
            v.iter()
                .map(|(f, d, c)| (f.to_string(), d.to_string(), *c))
                .collect()
        };
        assert_eq!(
            rows(&frames),
            owned(&[
                ("B", "180s", 0),
                ("Ha", "60s", 1),
                ("Ha", "600s", 2),
                ("Ha", "", 1)
            ])
        );
        // Counting by another rule keeps every group, with 0 where none counts.
        let only_new = overview_by(&frames, |frame| frame.own == Decision::New);
        assert_eq!(
            only_new.iter().map(|row| row.count).collect::<Vec<_>>(),
            [0, 1, 1, 1]
        );
        // 600 s × 2 + 60 s × 1, and no time for the row without a duration.
        assert_eq!(integration_seconds(&overview(&frames)), 1260.0);
        assert_eq!(hours_minutes(1260.0), "00:21");
        assert_eq!(hours_minutes(0.0), "00:00");
        assert_eq!(hours_minutes(29.0), "00:00");
        assert_eq!(hours_minutes(30.0), "00:01");
        assert_eq!(hours_minutes(3599.0), "01:00");
        assert_eq!(hours_minutes(90_000.0), "25:00");
        frames[4].own = Decision::Kept;
        frames[0].own = Decision::Discarded;
        assert_eq!(
            rows(&frames),
            owned(&[
                ("B", "180s", 1),
                ("Ha", "60s", 1),
                ("Ha", "600s", 1),
                ("Ha", "", 1)
            ])
        );
        let frame = |pier: Value| Frame {
            path: PathBuf::from("a.jpg"),
            metadata: json!({ "PierSide": pier }).as_object().unwrap().clone(),
            key: None,
            own: Decision::New,
            others: Decision::New,
            writable: false,
            original: None,
        };
        assert_eq!(frame(json!("East")).orientation(), Orientation::Rotated180);
        assert_eq!(
            frame(json!(" east ")).orientation(),
            Orientation::Rotated180
        );
        assert_eq!(frame(json!("West")).orientation(), Orientation::Normal);
        assert_eq!(frame(Value::Null).orientation(), Orientation::Normal);
        assert_eq!(COLUMNS.len(), 14);
        assert_eq!(
            Decision::from_record(&json!({"status":""})),
            Decision::Discarded
        );
        assert_eq!(
            Decision::Kept.aggregate(Decision::Discarded),
            Decision::Discarded
        );
    }
}
