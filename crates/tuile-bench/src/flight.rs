// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright (c) lapoule.dev

//! The flight as composed, one row per tape frame: `flight.parquet`
//! (`docs/23-flight-bench.md` §3.8).
//!
//! The composer is the one place that knows both the camera and the ground
//! under it, so the checker and the lab read the motion from this file
//! instead of deriving it again.
//!
//! Speeds and the turn rate are **backward differences**: the value at a
//! frame is the change since the frame before, over the tape's period (the
//! first frame takes the second's). A camera that is held is therefore at
//! exactly zero on every frame of the hold, whatever it did before; the
//! first frame after a stop is the one that still reads the motion that
//! brought it there. The ground speed is over the ground track at sea
//! level, as a waypoint path states its speeds.

use std::path::Path;
use std::sync::Arc;

use arrow_array::{ArrayRef, Float64Array, RecordBatch, StringArray, UInt16Array, UInt64Array};
use arrow_schema::{DataType, Field, Schema};
use glam::DVec3;
use tuile_core::geo::{ecef_to_geodetic, enu_frame};
use tuile_tape::follow::Ground;

use crate::compose::{radii, Composed};

/// One tape frame of the flight.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub tape_frame: u64,
    /// Its instant: the index times the tape's period, seconds.
    pub tape_s: f64,
    /// The scenario segment it belongs to.
    pub segment: u16,
    /// `path`, `hold`, `zoom` or `orbit`.
    pub segment_kind: String,
    pub lon_deg: f64,
    pub lat_deg: f64,
    /// Over the ellipsoid, metres.
    pub height_m: f64,
    /// The ground's height under the camera, over the ellipsoid, metres.
    pub ground_m: f64,
    /// `height_m - ground_m`.
    pub agl_m: f64,
    pub ground_speed_mps: f64,
    /// Positive upwards.
    pub vertical_speed_mps: f64,
    /// Degrees from north through east, in [0, 360). Not defined looking
    /// straight up or down, where it reads 0.
    pub heading_deg: f64,
    /// Degrees over the horizon.
    pub pitch_deg: f64,
    /// Degrees a second, positive clockwise seen from above.
    pub turn_rate_dps: f64,
}

/// The flight's rows, over `ground`.
pub fn rows(composed: &Composed, ground: &dyn Ground) -> Result<Vec<Row>, String> {
    let dt = composed.pace.period_s();
    let mut kind_of = vec![("", 0u16); composed.frames.len()];
    for (index, span) in composed.spans.iter().enumerate() {
        for slot in &mut kind_of[span.first..span.first + span.frames] {
            *slot = (span.kind, index as u16);
        }
    }
    struct Seen {
        lon: f64,
        lat: f64,
        height: f64,
        heading: f64,
        pitch: f64,
    }
    let seen: Vec<Seen> = composed
        .frames
        .iter()
        .map(|f| {
            let g = ecef_to_geodetic(DVec3::from(f.position));
            let enu = enu_frame(g);
            let d = DVec3::from(f.direction);
            let (east, north, up) = (d.dot(enu.x_axis), d.dot(enu.y_axis), d.dot(enu.z_axis));
            Seen {
                lon: g.lon.to_degrees(),
                lat: g.lat.to_degrees(),
                height: g.height,
                heading: east.atan2(north).to_degrees().rem_euclid(360.0),
                pitch: up.clamp(-1.0, 1.0).asin().to_degrees(),
            }
        })
        .collect();
    // What changed since the frame before, as (ground metres, up metres,
    // degrees turned).
    let step = |k: usize| {
        let (a, b) = (&seen[k - 1], &seen[k]);
        let (meridian, prime) = radii(a.lat);
        let north = (b.lat - a.lat).to_radians() * meridian;
        let east = (b.lon - a.lon).to_radians() * prime * a.lat.to_radians().cos();
        let mut turn = b.heading - a.heading;
        if turn > 180.0 {
            turn -= 360.0;
        } else if turn < -180.0 {
            turn += 360.0;
        }
        (north.hypot(east), b.height - a.height, turn)
    };
    (0..seen.len())
        .map(|k| {
            let s = &seen[k];
            let ground_m = ground
                .height(s.lon, s.lat)
                .ok_or_else(|| format!("the ground is not known at {:.5},{:.5}", s.lon, s.lat))?;
            let (along, up, turn) = if seen.len() < 2 {
                (0.0, 0.0, 0.0)
            } else {
                step(k.max(1))
            };
            Ok(Row {
                tape_frame: k as u64,
                tape_s: composed.pace.time_of(k as u64),
                segment: kind_of[k].1,
                segment_kind: kind_of[k].0.to_owned(),
                lon_deg: s.lon,
                lat_deg: s.lat,
                height_m: s.height,
                ground_m,
                agl_m: s.height - ground_m,
                ground_speed_mps: along / dt,
                vertical_speed_mps: up / dt,
                heading_deg: s.heading,
                pitch_deg: s.pitch,
                turn_rate_dps: turn / dt,
            })
        })
        .collect()
}

/// A float column: its name, and what reads it from a row.
type Column = (&'static str, fn(&Row) -> f64);

const F64S: [Column; 11] = [
    ("tape_s", |r| r.tape_s),
    ("lon_deg", |r| r.lon_deg),
    ("lat_deg", |r| r.lat_deg),
    ("height_m", |r| r.height_m),
    ("ground_m", |r| r.ground_m),
    ("agl_m", |r| r.agl_m),
    ("ground_speed_mps", |r| r.ground_speed_mps),
    ("vertical_speed_mps", |r| r.vertical_speed_mps),
    ("heading_deg", |r| r.heading_deg),
    ("pitch_deg", |r| r.pitch_deg),
    ("turn_rate_dps", |r| r.turn_rate_dps),
];

/// Writes `rows` to `path` as Parquet, Snappy, columns as the specification
/// names them and in its order.
pub fn write(rows: &[Row], path: &Path) -> Result<(), String> {
    let mut fields = vec![Field::new("tape_frame", DataType::UInt64, false)];
    let mut columns: Vec<ArrayRef> = vec![Arc::new(
        rows.iter().map(|r| r.tape_frame).collect::<UInt64Array>(),
    )];
    for (index, (name, get)) in F64S.iter().enumerate() {
        fields.push(Field::new(*name, DataType::Float64, false));
        columns.push(Arc::new(rows.iter().map(get).collect::<Float64Array>()));
        if index == 0 {
            fields.push(Field::new("segment", DataType::UInt16, false));
            columns.push(Arc::new(
                rows.iter().map(|r| r.segment).collect::<UInt16Array>(),
            ));
            fields.push(Field::new("segment_kind", DataType::Utf8, false));
            columns.push(Arc::new(
                rows.iter()
                    .map(|r| Some(r.segment_kind.as_str()))
                    .collect::<StringArray>(),
            ));
        }
    }
    let schema = Arc::new(Schema::new(fields));
    let batch = RecordBatch::try_new(Arc::clone(&schema), columns).map_err(|e| e.to_string())?;
    let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let props = parquet::file::properties::WriterProperties::builder()
        .set_compression(parquet::basic::Compression::SNAPPY)
        .build();
    let mut writer = parquet::arrow::ArrowWriter::try_new(file, schema, Some(props))
        .map_err(|e| e.to_string())?;
    writer.write(&batch).map_err(|e| e.to_string())?;
    writer.close().map_err(|e| e.to_string())?;
    Ok(())
}

/// Reads the rows of the file at `path` back.
pub fn read(path: &Path) -> Result<Vec<Row>, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let reader = parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder::try_new(file)
        .map_err(|e| e.to_string())?
        .build()
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for batch in reader {
        let batch = batch.map_err(|e| e.to_string())?;
        let f64s = |name: &str| -> Result<Float64Array, String> {
            batch
                .column_by_name(name)
                .and_then(|c| c.as_any().downcast_ref::<Float64Array>().cloned())
                .ok_or_else(|| format!("no f64 column {name}"))
        };
        let frames = batch
            .column_by_name("tape_frame")
            .and_then(|c| c.as_any().downcast_ref::<UInt64Array>().cloned())
            .ok_or("no tape_frame column")?;
        let segments = batch
            .column_by_name("segment")
            .and_then(|c| c.as_any().downcast_ref::<UInt16Array>().cloned())
            .ok_or("no segment column")?;
        let kinds = batch
            .column_by_name("segment_kind")
            .and_then(|c| c.as_any().downcast_ref::<StringArray>().cloned())
            .ok_or("no segment_kind column")?;
        let c: Vec<Float64Array> = F64S
            .iter()
            .map(|(name, _)| f64s(name))
            .collect::<Result<_, _>>()?;
        for i in 0..batch.num_rows() {
            out.push(Row {
                tape_frame: frames.value(i),
                tape_s: c[0].value(i),
                segment: segments.value(i),
                segment_kind: kinds.value(i).to_owned(),
                lon_deg: c[1].value(i),
                lat_deg: c[2].value(i),
                height_m: c[3].value(i),
                ground_m: c[4].value(i),
                agl_m: c[5].value(i),
                ground_speed_mps: c[6].value(i),
                vertical_speed_mps: c[7].value(i),
                heading_deg: c[8].value(i),
                pitch_deg: c[9].value(i),
                turn_rate_dps: c[10].value(i),
            });
        }
    }
    Ok(out)
}
