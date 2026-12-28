use std::path::PathBuf;

use serde_json::{Map, Value};

/// The metadata fields written by `createImageCache`, in its order.
pub const FIELDS: [&str; 35] = [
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
    // createImageCache's approximation of PixInsight's PSF Signal Weight.
    "PSFSignalWeight",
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
/// Index of the first reviewer-status column; the columns before it are
/// metadata (12 stored values and the computed Alt and Az).
pub const STATUS_COLUMN: usize = 14;

pub const COLUMNS: [&str; 16] = [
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
    "Alt",
    "Az",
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

    /// The value written to status files (unchanged file format).
    pub fn symbol(self) -> &'static str {
        match self {
            Self::New => "",
            Self::Kept => "\u{2714}",
            Self::Discarded => "\u{2718}",
        }
    }

    /// The symbol shown in the table. The bundled fonts have no U+2718, so a
    /// discard is shown as the heavy multiplication sign U+2716.
    pub fn display(self) -> &'static str {
        match self {
            Self::Discarded => "\u{2716}",
            other => other.symbol(),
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
    /// Altitude and azimuth of the target at the middle of the exposure, in
    /// degrees (`sky::altaz_of`), computed when the preview is read; not one of
    /// the stored metadata fields and never written anywhere.
    pub altaz: Option<(f64, f64)>,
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
            12 => self
                .altaz
                .map(|(altitude, _)| degrees(altitude))
                .unwrap_or_default(),
            // Rounded first, so 359.96 shows as 0.0 and not as 360.0.
            13 => self
                .altaz
                .map(|(_, azimuth)| degrees((azimuth * 10.0).round() / 10.0 % 360.0))
                .unwrap_or_default(),
            STATUS_COLUMN => self.own.display().into(),
            15 => self.others.display().into(),
            _ => self.text(COLUMNS[index]),
        }
    }
}

/// A degree value with one decimal, without a unit.
fn degrees(value: f64) -> String {
    format!("{value:.1}")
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

/// Date (`YYYY-MM-DD`, the first ten characters of `ExposureStart`) of the
/// latest loaded frame; frames without a date-like `ExposureStart` are ignored.
pub fn last_exposure_date(frames: &[Frame]) -> Option<String> {
    frames
        .iter()
        .map(|frame| frame.text("ExposureStart"))
        .filter_map(|start| {
            let date = start.get(..10)?;
            let bytes = date.as_bytes();
            let digits =
                |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_digit);
            (digits(0..4) && bytes[4] == b'-' && digits(5..7) && bytes[7] == b'-' && digits(8..10))
                .then(|| date.to_string())
        })
        .max()
}

/// The quality values plotted per frame, in this order.
pub const QUALITY_FIELDS: [&str; 5] = [
    "ADUMedian",
    "HFR",
    "Eccentricity",
    "DetectedStars",
    "PSFSignalWeight",
];

/// One frame of a quality graph.
#[derive(Clone, Debug, PartialEq)]
pub struct QualityPoint {
    pub path: PathBuf,
    pub discarded: bool,
    /// The [`QUALITY_FIELDS`] values; `None` when missing or not a number.
    pub values: [Option<f64>; 5],
}

/// The frames of one filter and exposure time, in exposure order.
#[derive(Clone, Debug, PartialEq)]
pub struct QualityGraph {
    pub row: OverviewRow,
    pub points: Vec<QualityPoint>,
}

impl QualityGraph {
    /// Lowest and highest value of each quality field over the graph's frames.
    pub fn ranges(&self) -> [Option<(f64, f64)>; 5] {
        std::array::from_fn(|field| {
            self.points
                .iter()
                .filter_map(|point| point.values[field])
                .fold(None, |range: Option<(f64, f64)>, value| {
                    Some(range.map_or((value, value), |(low, high)| {
                        (low.min(value), high.max(value))
                    }))
                })
        })
    }
}

/// One quality graph per filter and exposure time with at least one frame for
/// which `shown` is true (the frames the table lists), in the order of
/// [`overview`]. Each graph holds those frames of its group (discarded ones
/// marked), sorted by `ExposureStart`.
pub fn quality_graphs(frames: &[Frame], shown: impl Fn(&Frame) -> bool) -> Vec<QualityGraph> {
    overview_by(frames, &shown)
        .into_iter()
        .filter(|row| row.count > 0)
        .map(|row| {
            let mut members: Vec<&Frame> = frames
                .iter()
                .filter(|frame| {
                    shown(frame)
                        && frame.text("FilterName") == row.filter
                        && frame.number("Duration") == row.duration
                })
                .collect();
            members.sort_by_cached_key(|frame| (frame.text("ExposureStart"), frame.path.clone()));
            let points = members
                .into_iter()
                .map(|frame| QualityPoint {
                    path: frame.path.clone(),
                    discarded: frame.own == Decision::Discarded,
                    values: QUALITY_FIELDS.map(|field| frame.number(field)),
                })
                .collect();
            QualityGraph { row, points }
        })
        .collect()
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
        assert_eq!(FIELDS.len(), 35);
        let dated = |start: Value| Frame {
            path: PathBuf::from("a.jpg"),
            metadata: json!({ "ExposureStart": start })
                .as_object()
                .unwrap()
                .clone(),
            key: None,
            own: Decision::New,
            others: Decision::New,
            writable: true,
            original: None,
            altaz: None,
        };
        assert_eq!(
            last_exposure_date(&[
                dated(json!("2026-11-29 21:46:37")),
                dated(json!("2026-11-30 23:47:23")),
                dated(json!("2025-01-03 19:24:16")),
                dated(json!("garbage")),
                dated(Value::Null),
            ]),
            Some("2026-11-30".to_string())
        );
        assert_eq!(last_exposure_date(&[dated(json!("30.11.2026"))]), None);
        assert_eq!(last_exposure_date(&[]), None);
        // Files keep the U+2718 discard mark; the table shows U+2716.
        assert_eq!(Decision::Discarded.symbol(), "\u{2718}");
        assert_eq!(Decision::Discarded.display(), "\u{2716}");
        assert_eq!(Decision::Kept.display(), Decision::Kept.symbol());
        assert_eq!(FIELDS[12..14], ["Eccentricity", "PSFSignalWeight"]);
        assert_eq!(FIELDS[20..22], ["Telescope", "Alias"]);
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
            altaz: None,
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
        // Quality graphs: one per group that still has frames, all frames of the
        // group in exposure order, discarded ones marked.
        let mut timed = frames.clone();
        for (index, frame) in timed.iter_mut().enumerate() {
            frame.path = PathBuf::from(format!("{index}.jpg"));
            frame.metadata.insert(
                "ExposureStart".into(),
                json!(format!("2026-01-0{} 00:00", 9 - index)),
            );
            frame
                .metadata
                .insert("HFR".into(), json!(1.5 + index as f64));
        }
        timed[3].metadata.insert("HFR".into(), json!("n/a"));
        timed[0]
            .metadata
            .insert("PSFSignalWeight".into(), json!(1234.5));
        let graphs = quality_graphs(&timed, |_| true);
        let labels: Vec<_> = graphs
            .iter()
            .map(|g| (g.row.filter.as_str(), g.row.duration_text()))
            .collect();
        // Every shown frame counts, so the discarded B frame has a graph too.
        assert_eq!(
            labels,
            [
                ("B", "180s".to_string()),
                ("Ha", "60s".to_string()),
                ("Ha", "600s".to_string()),
                ("Ha", String::new())
            ]
        );
        // Only the frames a filter shows: groups without such frames vanish.
        let discarded_only = quality_graphs(&timed, |f| f.own == Decision::Discarded);
        let labels: Vec<_> = discarded_only
            .iter()
            .map(|g| (g.row.filter.as_str(), g.row.duration_text(), g.points.len()))
            .collect();
        assert_eq!(
            labels,
            [("B", "180s".to_string(), 1), ("Ha", "600s".to_string(), 1)]
        );
        let ha600 = &graphs[2];
        let order: Vec<_> = ha600
            .points
            .iter()
            .map(|p| p.path.to_str().unwrap())
            .collect();
        assert_eq!(order, ["3.jpg", "2.jpg", "0.jpg"]);
        assert_eq!(
            ha600.points.iter().map(|p| p.discarded).collect::<Vec<_>>(),
            [false, true, false]
        );
        assert_eq!(ha600.points[0].values[1], None);
        assert_eq!(ha600.ranges()[1], Some((1.5, 3.5)));
        assert_eq!(ha600.ranges()[0], None);
        // The signal weight is the fifth value; frames without it leave gaps.
        assert_eq!(QUALITY_FIELDS[4], "PSFSignalWeight");
        assert_eq!(ha600.points[2].values[4], Some(1234.5));
        assert_eq!(ha600.points[0].values[4], None);
        assert_eq!(ha600.ranges()[4], Some((1234.5, 1234.5)));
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
            altaz: None,
        };
        assert_eq!(frame(json!("East")).orientation(), Orientation::Rotated180);
        assert_eq!(
            frame(json!(" east ")).orientation(),
            Orientation::Rotated180
        );
        assert_eq!(frame(json!("West")).orientation(), Orientation::Normal);
        assert_eq!(frame(Value::Null).orientation(), Orientation::Normal);
        assert_eq!(COLUMNS.len(), 16);
        assert_eq!(COLUMNS[STATUS_COLUMN], "own-status");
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
