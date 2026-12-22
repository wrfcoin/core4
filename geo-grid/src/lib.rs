#![deny(missing_docs)]
#![warn(clippy::unwrap_used)]

//! Spatial cell/grid primitives for weather data indexing.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use thiserror::Error;

const EARTH_RADIUS_KM: f64 = 6_371.0;
const KM_PER_DEG_LAT: f64 = 111.0;

/// Errors returned by geo-grid constructors and queries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Error)]
pub enum GeoGridError {
    /// Latitude was outside the supported range.
    #[error("latitude must be in [-90, 90], got {0}")]
    InvalidLatitude(f64),
    /// Longitude was non-finite.
    #[error("longitude must be finite, got {0}")]
    InvalidLongitude(f64),
    /// Resolution must be non-zero.
    #[error("resolution_km must be >= 1")]
    InvalidResolution,
    /// Geohash string contained an invalid character.
    #[error("invalid geohash character encountered")]
    InvalidGeohashInput,
    /// No grid cells were provided when computing bounds.
    #[error("cannot compute bounds for an empty cell slice")]
    EmptyCells,
    /// Cells provided to bounds computation did not share a resolution.
    #[error("cannot compute bounds for cells with mixed resolutions")]
    ResolutionMismatch,
}

/// Axis-aligned geographic bounds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BoundingBox {
    /// Minimum latitude (degrees).
    pub min_lat: f64,
    /// Maximum latitude (degrees).
    pub max_lat: f64,
    /// Minimum longitude (degrees).
    pub min_lon: f64,
    /// Maximum longitude (degrees).
    pub max_lon: f64,
}

/// Canonical quantized geographic grid cell.
///
/// Derives `Ord` so `GeoCell` can be used as a `BTreeMap` key, enabling deterministic
/// iteration order in consensus-critical paths without a manual sort step.
/// Ordering is lexicographic by `(lat_idx, lon_idx, resolution_km)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct GeoCell {
    /// Quantized latitude row index.
    pub lat_idx: i32,
    /// Quantized longitude column index.
    pub lon_idx: i32,
    /// Cell edge resolution in kilometers.
    pub resolution_km: u8,
}

/// A bounded collection of grid cells.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GeoGrid {
    /// Cells contained in this grid selection.
    pub cells: Vec<GeoCell>,
    /// Bounding box covering all returned cells.
    pub bounds: BoundingBox,
}

impl GeoCell {
    /// Quantizes a latitude/longitude point into a grid cell.
    pub fn from_lat_lon(lat: f64, lon: f64, resolution_km: u8) -> Result<Self, GeoGridError> {
        validate_lat_lon_resolution(lat, lon, resolution_km)?;
        let cell_deg = cell_size_deg(resolution_km);
        let lat_cells = lat_cell_count(resolution_km);
        let lon_cells = lon_cell_count(resolution_km);

        let clamped_lat = lat.clamp(-90.0, 90.0 - f64::EPSILON);
        let normalized_lon = normalize_lon(lon);

        let mut lat_idx = ((clamped_lat + 90.0) / cell_deg).floor() as i32;
        lat_idx = lat_idx.clamp(0, lat_cells - 1);

        let mut lon_idx = ((normalized_lon + 180.0) / cell_deg).floor() as i32;
        lon_idx = wrap_index(lon_idx, lon_cells);

        Ok(Self {
            lat_idx,
            lon_idx,
            resolution_km,
        })
    }

    /// Returns neighboring cells in the Moore neighborhood (8-way where available).
    pub fn neighbors(&self) -> Vec<GeoCell> {
        let lat_cells = lat_cell_count(self.resolution_km);
        let lon_cells = lon_cell_count(self.resolution_km);
        let mut dedup = BTreeSet::<(i32, i32)>::new();
        let mut neighbors = Vec::new();

        for d_lat in -1..=1 {
            for d_lon in -1..=1 {
                if d_lat == 0 && d_lon == 0 {
                    continue;
                }
                let next_lat = self.lat_idx + d_lat;
                if next_lat < 0 || next_lat >= lat_cells {
                    continue;
                }
                let next_lon = wrap_index(self.lon_idx + d_lon, lon_cells);
                if next_lat == self.lat_idx && next_lon == self.lon_idx {
                    continue;
                }
                if dedup.insert((next_lat, next_lon)) {
                    neighbors.push(GeoCell {
                        lat_idx: next_lat,
                        lon_idx: next_lon,
                        resolution_km: self.resolution_km,
                    });
                }
            }
        }

        neighbors
    }

    /// Returns the center latitude/longitude of this cell.
    ///
    /// For partial cells at the upper latitude or longitude boundary, returns the
    /// midpoint of the clipped span so `from_lat_lon` maps the center back to the
    /// originating cell.
    pub fn center(&self) -> (f64, f64) {
        let step = cell_size_deg(self.resolution_km);
        let lat_lo = -90.0 + f64::from(self.lat_idx) * step;
        let lat_hi = (lat_lo + step).min(90.0);
        let lat = ((lat_lo + lat_hi) * 0.5).clamp(-90.0, 90.0);

        let lon_lo = -180.0 + f64::from(self.lon_idx) * step;
        let lon_hi = (lon_lo + step).min(180.0);
        let lon_mid = (lon_lo + lon_hi) * 0.5;
        let lon = if lon_mid >= 180.0 {
            lon_lo.clamp(-180.0, 180.0)
        } else {
            normalize_lon(lon_mid)
        };
        (lat, lon)
    }
}

impl GeoGrid {
    /// Collect cells whose centers are within `radius_km` of `center`.
    pub fn cells_within_radius(center: GeoCell, radius_km: f64) -> Self {
        let radius = radius_km.max(0.0);
        let lat_scan = ((radius / f64::from(center.resolution_km)).ceil() as i32).max(0);
        let lat_cells = lat_cell_count(center.resolution_km);
        let lon_cells = lon_cell_count(center.resolution_km);
        let mut seen = BTreeSet::<(i32, i32)>::new();
        let mut cells = Vec::new();
        let center_point = center.center();

        for d_lat in -lat_scan..=lat_scan {
            let lat_idx = center.lat_idx + d_lat;
            if lat_idx < 0 || lat_idx >= lat_cells {
                continue;
            }
            let row_center_lat =
                -90.0 + (f64::from(lat_idx) + 0.5) * cell_size_deg(center.resolution_km);
            let lon_cell_km = (f64::from(center.resolution_km)
                * row_center_lat.to_radians().cos().abs())
            .max(0.1);
            let lon_scan = ((radius / lon_cell_km).ceil() as i32)
                .max(lat_scan)
                .min(lon_cells / 2);

            for d_lon in -lon_scan..=lon_scan {
                let lon_idx = wrap_index(center.lon_idx + d_lon, lon_cells);
                if !seen.insert((lat_idx, lon_idx)) {
                    continue;
                }
                let candidate = GeoCell {
                    lat_idx,
                    lon_idx,
                    resolution_km: center.resolution_km,
                };
                if haversine_km(center_point, candidate.center()) <= radius {
                    cells.push(candidate);
                }
            }
        }

        if cells.is_empty() {
            cells.push(center);
        }

        let bounds = bounds_for_cells(&cells);
        Self { cells, bounds }
    }
}

fn validate_lat_lon_resolution(lat: f64, lon: f64, resolution_km: u8) -> Result<(), GeoGridError> {
    if !(lat.is_finite() && (-90.0..=90.0).contains(&lat)) {
        return Err(GeoGridError::InvalidLatitude(lat));
    }
    if !lon.is_finite() {
        return Err(GeoGridError::InvalidLongitude(lon));
    }
    if resolution_km == 0 {
        return Err(GeoGridError::InvalidResolution);
    }
    Ok(())
}

fn cell_size_deg(resolution_km: u8) -> f64 {
    f64::from(resolution_km) / KM_PER_DEG_LAT
}

fn lat_cell_count(resolution_km: u8) -> i32 {
    (180.0 / cell_size_deg(resolution_km)).ceil() as i32
}

fn lon_cell_count(resolution_km: u8) -> i32 {
    (360.0 / cell_size_deg(resolution_km)).ceil() as i32
}

fn wrap_index(idx: i32, total: i32) -> i32 {
    idx.rem_euclid(total)
}

fn normalize_lon(lon: f64) -> f64 {
    let wrapped = (lon + 180.0).rem_euclid(360.0) - 180.0;
    if wrapped == 180.0 { -180.0 } else { wrapped }
}

/// Compute the great-circle distance in kilometres between two `(lat, lon)` points
/// using the haversine formula.
pub fn haversine_km(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (lat1, lon1) = (a.0.to_radians(), a.1.to_radians());
    let (lat2, lon2) = (b.0.to_radians(), b.1.to_radians());
    let d_lat = lat2 - lat1;
    let d_lon = lon2 - lon1;
    let sin_dlat = (d_lat / 2.0).sin();
    let sin_dlon = (d_lon / 2.0).sin();
    let aa = sin_dlat * sin_dlat + lat1.cos() * lat2.cos() * sin_dlon * sin_dlon;
    let c = 2.0 * aa.sqrt().atan2((1.0 - aa).sqrt());
    EARTH_RADIUS_KM * c
}

/// Compute axis-aligned bounds for a non-empty slice of cells sharing a single resolution.
pub fn try_bounds_for_cells(cells: &[GeoCell]) -> Result<BoundingBox, GeoGridError> {
    let first = *cells.first().ok_or(GeoGridError::EmptyCells)?;
    if first.resolution_km == 0 {
        return Err(GeoGridError::InvalidResolution);
    }
    let lat_cells = lat_cell_count(first.resolution_km);
    let lon_cells = lon_cell_count(first.resolution_km);
    for c in cells {
        if c.resolution_km != first.resolution_km {
            return Err(GeoGridError::ResolutionMismatch);
        }
        if c.lat_idx < 0 || c.lat_idx >= lat_cells {
            return Err(GeoGridError::InvalidLatitude(f64::from(c.lat_idx)));
        }
        if c.lon_idx < 0 || c.lon_idx >= lon_cells {
            return Err(GeoGridError::InvalidLongitude(f64::from(c.lon_idx)));
        }
    }
    Ok(bounds_for_cells(cells))
}

fn bounds_for_cells(cells: &[GeoCell]) -> BoundingBox {
    debug_assert!(!cells.is_empty());
    let first = cells[0];
    let step = cell_size_deg(first.resolution_km);
    let cell_lat_bounds = |cell: GeoCell| -> (f64, f64) {
        let lo = -90.0 + f64::from(cell.lat_idx) * step;
        (lo.clamp(-90.0, 90.0), (lo + step).min(90.0))
    };
    let cell_lon_bounds = |cell: GeoCell| -> (f64, f64) {
        let lo = (-180.0 + f64::from(cell.lon_idx) * step).clamp(-180.0, 180.0);
        let hi = (lo + step).min(180.0);
        (lo, hi)
    };
    let (mut min_lat, mut max_lat) = cell_lat_bounds(first);
    let (mut raw_min_lon, mut raw_max_lon) = cell_lon_bounds(first);
    let mut intervals = vec![(raw_min_lon, raw_max_lon)];

    for cell in &cells[1..] {
        let (lo, hi) = cell_lat_bounds(*cell);
        min_lat = min_lat.min(lo);
        max_lat = max_lat.max(hi);
        let (llo, lhi) = cell_lon_bounds(*cell);
        raw_min_lon = raw_min_lon.min(llo);
        raw_max_lon = raw_max_lon.max(lhi);
        intervals.push((llo, lhi));
    }

    if intervals.len() == 1 {
        return BoundingBox {
            min_lat,
            max_lat,
            min_lon: raw_min_lon,
            max_lon: raw_max_lon,
        };
    }

    // Compare unshifted union span on [-180, 180] against dateline-wrapped span
    // where negative-side intervals shift by +360.
    let normal_span = raw_max_lon - raw_min_lon;
    let can_shift = intervals.iter().all(|(lo, hi)| *lo >= 0.0 || *hi <= 0.0);
    let (min_lon, max_lon) = if can_shift {
        let (mut s_min, mut s_max) = (f64::INFINITY, f64::NEG_INFINITY);
        for (lo, hi) in &intervals {
            let (sl, sh) = if *hi <= 0.0 { (lo + 360.0, hi + 360.0) } else { (*lo, *hi) };
            s_min = s_min.min(sl);
            s_max = s_max.max(sh);
        }
        let shifted_span = s_max - s_min;
        if shifted_span < normal_span {
            let wrap_hi = |v: f64| if v > 180.0 { v - 360.0 } else { v };
            (wrap_hi(s_min), wrap_hi(s_max))
        } else {
            (raw_min_lon, raw_max_lon)
        }
    } else {
        (raw_min_lon, raw_max_lon)
    };

    BoundingBox {
        min_lat: min_lat.clamp(-90.0, 90.0),
        max_lat: max_lat.clamp(-90.0, 90.0),
        min_lon,
        max_lon,
    }
}

/// Lambert conformal conic projection parameters for weather-radar grid alignment.
/// Projects geodetic (lat, lon) to Cartesian (x_km, y_km) with low angular distortion.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LambertConformal {
    /// First standard parallel (degrees).
    pub sp1_deg: f64,
    /// Second standard parallel (degrees).
    pub sp2_deg: f64,
    /// Central meridian (degrees).
    pub lon0_deg: f64,
    /// Projection origin latitude (degrees).
    pub lat0_deg: f64,
}

impl LambertConformal {
    const R_KM: f64 = 6_371.0;

    /// Project geodetic to Cartesian (km from origin).
    pub fn project(&self, lat_deg: f64, lon_deg: f64) -> (f64, f64) {
        let (sp1, sp2, lon0, lat0) = (
            self.sp1_deg.to_radians(),
            self.sp2_deg.to_radians(),
            self.lon0_deg.to_radians(),
            self.lat0_deg.to_radians(),
        );
        let lat = lat_deg.to_radians();
        let lon = lon_deg.to_radians();
        let n = if (sp1 - sp2).abs() < 1e-10 {
            sp1.sin()
        } else {
            (sp1.cos().ln() - sp2.cos().ln())
                / ((std::f64::consts::FRAC_PI_4 + sp2 / 2.0).tan().ln()
                    - (std::f64::consts::FRAC_PI_4 + sp1 / 2.0).tan().ln())
        };
        let f =
            sp1.cos() * (std::f64::consts::FRAC_PI_4 + sp1 / 2.0).tan().powf(n) / n;
        let rho = |phi: f64| {
            Self::R_KM * f / (std::f64::consts::FRAC_PI_4 + phi / 2.0).tan().powf(n)
        };
        let rho_val = rho(lat);
        let rho0 = rho(lat0);
        let theta = n * (lon - lon0);
        (rho_val * theta.sin(), rho0 - rho_val * theta.cos())
    }

    /// Inverse project Cartesian (km) back to geodetic.
    pub fn unproject(&self, x_km: f64, y_km: f64) -> (f64, f64) {
        let (sp1, sp2, lon0, lat0) = (
            self.sp1_deg.to_radians(),
            self.sp2_deg.to_radians(),
            self.lon0_deg.to_radians(),
            self.lat0_deg.to_radians(),
        );
        let n = if (sp1 - sp2).abs() < 1e-10 {
            sp1.sin()
        } else {
            (sp1.cos().ln() - sp2.cos().ln())
                / ((std::f64::consts::FRAC_PI_4 + sp2 / 2.0).tan().ln()
                    - (std::f64::consts::FRAC_PI_4 + sp1 / 2.0).tan().ln())
        };
        let f =
            sp1.cos() * (std::f64::consts::FRAC_PI_4 + sp1 / 2.0).tan().powf(n) / n;
        let rho0 =
            Self::R_KM * f / (std::f64::consts::FRAC_PI_4 + lat0 / 2.0).tan().powf(n);
        let rho = (x_km.powi(2) + (rho0 - y_km).powi(2)).sqrt() * n.signum();
        let theta = (x_km / rho).atan2((rho0 - y_km) / rho);
        let lat = 2.0 * (Self::R_KM * f / rho).powf(1.0 / n).atan()
            - std::f64::consts::FRAC_PI_2;
        let lon = theta / n + lon0;
        (lat.to_degrees(), lon.to_degrees())
    }

    fn cone_constant(&self) -> Option<f64> {
        if !(self.sp1_deg.is_finite()
            && self.sp2_deg.is_finite()
            && self.lon0_deg.is_finite()
            && self.lat0_deg.is_finite())
        {
            return None;
        }
        if self.sp1_deg.abs() >= 90.0
            || self.sp2_deg.abs() >= 90.0
            || self.lat0_deg.abs() >= 90.0
        {
            return None;
        }
        let sp1 = self.sp1_deg.to_radians();
        let sp2 = self.sp2_deg.to_radians();
        let n = if (sp1 - sp2).abs() < 1e-10 {
            sp1.sin()
        } else {
            let denom = (std::f64::consts::FRAC_PI_4 + sp2 / 2.0).tan().ln()
                - (std::f64::consts::FRAC_PI_4 + sp1 / 2.0).tan().ln();
            if denom.abs() < 1e-12 {
                return None;
            }
            (sp1.cos().ln() - sp2.cos().ln()) / denom
        };
        if !n.is_finite() || n.abs() < 1e-10 {
            return None;
        }
        Some(n)
    }

    /// Checked forward projection returning `None` for degenerate parameters,
    /// poles, or non-finite inputs/outputs.
    pub fn try_project(&self, lat_deg: f64, lon_deg: f64) -> Option<(f64, f64)> {
        if !(lat_deg.is_finite() && (-90.0..=90.0).contains(&lat_deg) && lon_deg.is_finite()) {
            return None;
        }
        if lat_deg.abs() >= 90.0 {
            return None;
        }
        let _ = self.cone_constant()?;
        let (x, y) = self.project(lat_deg, lon_deg);
        (x.is_finite() && y.is_finite()).then_some((x, y))
    }

    /// Checked inverse projection returning `None` for degenerate parameters or
    /// non-finite inputs/outputs.
    pub fn try_unproject(&self, x_km: f64, y_km: f64) -> Option<(f64, f64)> {
        if !(x_km.is_finite() && y_km.is_finite()) {
            return None;
        }
        let _ = self.cone_constant()?;
        let (lat, lon) = self.unproject(x_km, y_km);
        (lat.is_finite() && lon.is_finite() && (-90.0..=90.0).contains(&lat)).then_some((lat, lon))
    }
}

const GEOHASH_CHARS: &[u8] = b"0123456789bcdefghjkmnpqrstuvwxyz";

/// Encode (lat, lon) to a geohash string of the given precision (1–12).
///
/// Returns an error if lat/lon are out of range or precision is 0.
pub fn geohash_encode(lat: f64, lon: f64, precision: usize) -> Result<String, GeoGridError> {
    if !(-90.0..=90.0).contains(&lat) {
        return Err(GeoGridError::InvalidLatitude(lat));
    }
    if !(-180.0..=180.0).contains(&lon) {
        return Err(GeoGridError::InvalidLongitude(lon));
    }
    if precision == 0 || precision > 12 {
        return Err(GeoGridError::InvalidResolution);
    }
    let bits = precision * 5;
    let mut lat_range = (-90.0_f64, 90.0_f64);
    let mut lon_range = (-180.0_f64, 180.0_f64);
    let mut hash = String::with_capacity(precision);
    let mut acc: u8 = 0;
    let mut bit_pos = 0usize;
    let mut char_count = 0usize;
    let mut use_lon = true;
    for _ in 0..bits {
        let mid;
        if use_lon {
            mid = (lon_range.0 + lon_range.1) / 2.0;
            if lon >= mid {
                acc = (acc << 1) | 1;
                lon_range.0 = mid;
            } else {
                acc <<= 1;
                lon_range.1 = mid;
            }
        } else {
            mid = (lat_range.0 + lat_range.1) / 2.0;
            if lat >= mid {
                acc = (acc << 1) | 1;
                lat_range.0 = mid;
            } else {
                acc <<= 1;
                lat_range.1 = mid;
            }
        }
        use_lon = !use_lon;
        bit_pos += 1;
        if bit_pos == 5 {
            hash.push(GEOHASH_CHARS[acc as usize] as char);
            acc = 0;
            bit_pos = 0;
            char_count += 1;
            if char_count == precision {
                break;
            }
        }
    }
    Ok(hash)
}

/// Decode a geohash string to (lat, lon) center point.
pub fn geohash_decode(hash: &str) -> Result<(f64, f64), GeoGridError> {
    if hash.is_empty() || hash.len() > 12 {
        return Err(GeoGridError::InvalidGeohashInput);
    }
    let mut lat_range = (-90.0_f64, 90.0_f64);
    let mut lon_range = (-180.0_f64, 180.0_f64);
    let mut use_lon = true;
    for ch in hash.chars() {
        let byte = u8::try_from(ch).map_err(|_| GeoGridError::InvalidGeohashInput)?;
        let idx = GEOHASH_CHARS
            .iter()
            .position(|&b| b == byte)
            .ok_or(GeoGridError::InvalidGeohashInput)?;
        let bits = idx as u8;
        for shift in (0..5).rev() {
            let bit = (bits >> shift) & 1;
            if use_lon {
                let mid = (lon_range.0 + lon_range.1) / 2.0;
                if bit == 1 {
                    lon_range.0 = mid;
                } else {
                    lon_range.1 = mid;
                }
            } else {
                let mid = (lat_range.0 + lat_range.1) / 2.0;
                if bit == 1 {
                    lat_range.0 = mid;
                } else {
                    lat_range.1 = mid;
                }
            }
            use_lon = !use_lon;
        }
    }
    Ok((
        (lat_range.0 + lat_range.1) / 2.0,
        (lon_range.0 + lon_range.1) / 2.0,
    ))
}

/// Data density classification for a geographic cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DataDensity {
    /// Fewer than 0.1 active stations per 100 km².
    Sparse,
    /// 0.1–1.0 active stations per 100 km².
    Normal,
    /// More than 1.0 active stations per 100 km².
    Dense,
}

impl DataDensity {
    /// Classify density from a station count and approximate cell area.
    pub fn classify(station_count: u32, area_km2: f64) -> Self {
        if area_km2 <= 0.0 {
            return Self::Dense;
        }
        let density = f64::from(station_count) / area_km2 * 100.0;
        if density < 0.1 {
            Self::Sparse
        } else if density <= 1.0 {
            Self::Normal
        } else {
            Self::Dense
        }
    }
}

/// A geographic grid cell annotated with its weather-data scarcity level.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScarcityRegion {
    /// The grid cell this region covers.
    pub cell: GeoCell,
    /// Density classification for this cell.
    pub density: DataDensity,
    /// Number of active stations inside this cell.
    pub station_count: u32,
    /// Approximate cell area (km²).
    pub area_km2: f64,
}

impl ScarcityRegion {
    /// Build a ScarcityRegion and classify its density automatically.
    pub fn new(cell: GeoCell, station_count: u32, area_km2: f64) -> Self {
        let density = DataDensity::classify(station_count, area_km2);
        Self {
            cell,
            density,
            station_count,
            area_km2,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_quantization_round_trips() {
        let samples = [
            (0.0, 0.0),
            (45.1234, -122.8765),
            (-33.865, 151.2094),
            (89.999, 179.999),
        ];

        for (lat, lon) in samples {
            let cell = GeoCell::from_lat_lon(lat, lon, 10).expect("cell should quantize");
            let center = cell.center();
            let round_trip =
                GeoCell::from_lat_lon(center.0, center.1, 10).expect("center should quantize");
            assert_eq!(cell, round_trip);
        }
    }

    #[test]
    fn neighbor_counts_at_poles_and_equator() {
        let equator = GeoCell::from_lat_lon(0.0, 0.0, 10).expect("equator cell");
        let north_pole = GeoCell::from_lat_lon(89.9999, 0.0, 10).expect("north pole cell");
        let south_pole = GeoCell::from_lat_lon(-89.9999, 0.0, 10).expect("south pole cell");

        assert_eq!(equator.neighbors().len(), 8);
        assert!(north_pole.neighbors().len() <= 5);
        assert!(south_pole.neighbors().len() <= 5);
    }

    #[test]
    fn radius_query_includes_center_cell() {
        let center = GeoCell::from_lat_lon(37.7749, -122.4194, 10).expect("center");
        let grid = GeoGrid::cells_within_radius(center, 0.0);
        assert_eq!(grid.cells.len(), 1);
        assert_eq!(grid.cells[0], center);
    }

    #[test]
    fn radius_query_with_nonzero_radius_returns_multiple_cells() {
        let center = GeoCell::from_lat_lon(37.7749, -122.4194, 10).expect("center");
        let grid = GeoGrid::cells_within_radius(center, 30.0);
        assert!(grid.cells.len() > 1);
        assert!(grid.cells.contains(&center));
    }

    #[test]
    fn anti_meridian_bounds_are_not_degenerate() {
        let left = GeoCell::from_lat_lon(0.0, 179.9, 10).expect("left");
        let right = GeoCell::from_lat_lon(0.0, -179.9, 10).expect("right");
        let grid = GeoGrid {
            cells: vec![left, right],
            bounds: bounds_for_cells(&[left, right]),
        };

        assert_ne!(grid.bounds.min_lon, grid.bounds.max_lon);
        assert!(grid.bounds.min_lon > grid.bounds.max_lon);
    }

    #[test]
    fn high_latitude_radius_expands_longitude_scan() {
        let center = GeoCell::from_lat_lon(89.9, 0.0, 10).expect("center");
        let grid = GeoGrid::cells_within_radius(center, 10.0);
        assert!(grid.cells.len() > 8);
    }

    #[test]
    fn grid_serde_round_trip() {
        let center = GeoCell::from_lat_lon(37.7749, -122.4194, 10).expect("center");
        let grid = GeoGrid::cells_within_radius(center, 25.0);
        let encoded = serde_json::to_string(&grid).expect("serialize");
        let decoded: GeoGrid = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(grid.cells, decoded.cells);
        assert!((grid.bounds.min_lat - decoded.bounds.min_lat).abs() < 1e-9);
        assert!((grid.bounds.max_lat - decoded.bounds.max_lat).abs() < 1e-9);
        assert!((grid.bounds.min_lon - decoded.bounds.min_lon).abs() < 1e-9);
        assert!((grid.bounds.max_lon - decoded.bounds.max_lon).abs() < 1e-9);
    }

    #[test]
    fn lambert_project_unproject_roundtrip() {
        let proj = LambertConformal {
            sp1_deg: 25.0,
            sp2_deg: 60.0,
            lon0_deg: -95.0,
            lat0_deg: 23.0,
        };
        let (x, y) = proj.project(40.0, -105.0);
        let (lat2, lon2) = proj.unproject(x, y);
        assert!((lat2 - 40.0).abs() < 0.001, "lat roundtrip");
        assert!((lon2 - -105.0).abs() < 0.001, "lon roundtrip");
    }

    #[test]
    fn geohash_encode_decode_roundtrip() {
        let (lat, lon) = (51.5074, -0.1278);
        let h = geohash_encode(lat, lon, 7).unwrap();
        assert_eq!(h.len(), 7);
        let (dlat, dlon) = geohash_decode(&h).unwrap();
        assert!((dlat - lat).abs() < 0.01, "decoded lat close");
        assert!((dlon - lon).abs() < 0.01, "decoded lon close");
    }

    #[test]
    fn scarcity_region_density_classification() {
        let cell = GeoCell::from_lat_lon(40.0, -105.0, 50).unwrap();
        let sparse = ScarcityRegion::new(cell, 0, 10_000.0);
        assert_eq!(sparse.density, DataDensity::Sparse);

        let dense = ScarcityRegion::new(cell, 500, 1_000.0);
        assert_eq!(dense.density, DataDensity::Dense);
    }

    #[test]
    fn partial_edge_band_centers_round_trip_at_non_dividing_resolutions() {
        for res in [10u8, 13, 50, 200, 254, 255] {
            let last_lat = lat_cell_count(res) - 1;
            let last_lon = lon_cell_count(res) - 1;
            for (lat_idx, lon_idx) in [(last_lat, 0), (0, last_lon), (last_lat, last_lon)] {
                let cell = GeoCell {
                    lat_idx,
                    lon_idx,
                    resolution_km: res,
                };
                let (lat, lon) = cell.center();
                assert!(lat.is_finite() && lon.is_finite());
                let mapped = GeoCell::from_lat_lon(lat, lon, res).expect("center maps back");
                assert_eq!(
                    mapped, cell,
                    "res={res} cell=({lat_idx},{lon_idx}) center=({lat},{lon}) -> ({},{})",
                    mapped.lat_idx, mapped.lon_idx
                );
            }
        }
    }

    #[test]
    fn antimeridian_equality_and_adjacent_sides() {
        let west = GeoCell::from_lat_lon(0.0, -180.0, 10).unwrap();
        let east = GeoCell::from_lat_lon(0.0, 180.0, 10).unwrap();
        assert_eq!(west, east);
        let just_west = GeoCell::from_lat_lon(0.0, -179.9999, 10).unwrap();
        let just_east = GeoCell::from_lat_lon(0.0, 179.9999, 10).unwrap();
        assert_ne!(just_west, just_east);
    }

    #[test]
    fn coarsest_grid_neighbors_have_no_self_or_duplicates_and_clip_poles() {
        let res = 255u8;
        let last_lat = lat_cell_count(res) - 1;
        let last_lon = lon_cell_count(res) - 1;
        for (lat_idx, lon_idx) in [(0, 0), (last_lat, last_lon), (last_lat / 2, 0)] {
            let cell = GeoCell { lat_idx, lon_idx, resolution_km: res };
            let ns = cell.neighbors();
            let unique: BTreeSet<_> = ns.iter().copied().collect();
            assert_eq!(unique.len(), ns.len(), "duplicate neighbor");
            assert!(!unique.contains(&cell), "neighbor list must not contain self");
            assert!(ns.iter().all(|n| n.lat_idx >= 0 && n.lat_idx <= last_lat));
            if lat_idx == 0 || lat_idx == last_lat {
                assert!(ns.len() <= 5);
            } else {
                assert_eq!(ns.len(), 8);
            }
        }
    }

    #[test]
    fn radius_query_matches_brute_force_across_dateline_and_threshold() {
        let res = 255u8;
        let lat_cells = lat_cell_count(res);
        let lon_cells = lon_cell_count(res);
        let center = GeoCell::from_lat_lon(0.0, 179.5, res).unwrap();

        let brute = |radius: f64| -> BTreeSet<GeoCell> {
            let cp = center.center();
            let mut set = BTreeSet::new();
            for lat_idx in 0..lat_cells {
                for lon_idx in 0..lon_cells {
                    let c = GeoCell { lat_idx, lon_idx, resolution_km: res };
                    if haversine_km(cp, c.center()) <= radius {
                        set.insert(c);
                    }
                }
            }
            set
        };

        let zero = GeoGrid::cells_within_radius(center, 0.0);
        assert_eq!(zero.cells, vec![center]);
        assert!(zero.bounds.min_lat <= center.center().0 && center.center().0 <= zero.bounds.max_lat);

        let nearest_dist = center
            .neighbors()
            .into_iter()
            .map(|n| haversine_km(center.center(), n.center()))
            .fold(f64::INFINITY, f64::min);
        let at_thresh = GeoGrid::cells_within_radius(center, nearest_dist + 1e-6);
        let got: BTreeSet<_> = at_thresh.cells.iter().copied().collect();
        assert_eq!(got, brute(nearest_dist + 1e-6));
        assert!(got.len() > 1);

        let wide = GeoGrid::cells_within_radius(center, 400.0);
        let wide_set: BTreeSet<_> = wide.cells.iter().copied().collect();
        assert_eq!(wide_set, brute(400.0));
        assert!(wide_set.iter().any(|c| c.center().1 < 0.0) && wide_set.iter().any(|c| c.center().1 > 0.0));
    }

    #[test]
    fn checked_bounds_rejects_longitude_index_at_cell_count() {
        let lon_cells = lon_cell_count(10);
        let last = GeoCell { lat_idx: 0, lon_idx: lon_cells - 1, resolution_km: 10 };
        assert!(try_bounds_for_cells(&[last]).is_ok());
        let outside = GeoCell { lon_idx: lon_cells, ..last };
        assert_eq!(
            try_bounds_for_cells(&[outside]),
            Err(GeoGridError::InvalidLongitude(f64::from(lon_cells))),
            "the first longitude cell beyond the grid must be refused"
        );
    }

    #[test]
    fn try_bounds_for_cells_rejects_empty_and_mixed_resolutions() {
        assert_eq!(try_bounds_for_cells(&[]), Err(GeoGridError::EmptyCells));
        let a = GeoCell::from_lat_lon(0.0, 0.0, 10).unwrap();
        let b = GeoCell::from_lat_lon(0.0, 0.0, 20).unwrap();
        assert_eq!(try_bounds_for_cells(&[a, b]), Err(GeoGridError::ResolutionMismatch));
        assert!(try_bounds_for_cells(&[a]).is_ok());

        // Zero resolution and out-of-range indices rejected.
        let zero_res = GeoCell { lat_idx: 0, lon_idx: 0, resolution_km: 0 };
        assert_eq!(try_bounds_for_cells(&[zero_res]), Err(GeoGridError::InvalidResolution));
        let bad_lat = GeoCell { lat_idx: lat_cell_count(10), lon_idx: 0, resolution_km: 10 };
        assert!(matches!(try_bounds_for_cells(&[bad_lat]), Err(GeoGridError::InvalidLatitude(_))));
        let bad_lon = GeoCell { lat_idx: 0, lon_idx: -1, resolution_km: 10 };
        assert!(matches!(try_bounds_for_cells(&[bad_lon]), Err(GeoGridError::InvalidLongitude(_))));

        // Final-band singleton at lon=179.99, res=254 stays clipped at 180.0 (no dateline wrap).
        let final_cell = GeoCell::from_lat_lon(0.0, 179.99, 254).unwrap();
        let sb = try_bounds_for_cells(&[final_cell]).unwrap();
        assert!(sb.min_lon > 170.0 && sb.max_lon == 180.0, "unexpected singleton bounds: {sb:?}");

        // Genuine wrapped pair across the dateline.
        let west_edge = GeoCell::from_lat_lon(0.0, -179.99, 254).unwrap();
        let wb = try_bounds_for_cells(&[final_cell, west_edge]).unwrap();
        assert!(wb.min_lon > 170.0 && wb.max_lon < -170.0, "unexpected wrapped bounds: {wb:?}");
    }

    #[test]
    fn lambert_roundtrip_and_degenerate_inputs() {
        let proj = LambertConformal {
            sp1_deg: 25.0,
            sp2_deg: 60.0,
            lon0_deg: -95.0,
            lat0_deg: 23.0,
        };
        for (lat, lon) in [(23.0, -95.0), (40.0, -105.0), (40.0, -85.0)] {
            let (x, y) = proj.try_project(lat, lon).expect("valid projection");
            let (lat2, lon2) = proj.try_unproject(x, y).expect("valid inverse");
            assert!((lat2 - lat).abs() < 1e-6);
            assert!((lon2 - lon).abs() < 1e-6);
        }
        let equator_tangent = LambertConformal { sp1_deg: 0.0, sp2_deg: 0.0, lon0_deg: 0.0, lat0_deg: 0.0 };
        assert!(equator_tangent.try_project(10.0, 10.0).is_none());
        let symmetric = LambertConformal { sp1_deg: 30.0, sp2_deg: -30.0, lon0_deg: 0.0, lat0_deg: 0.0 };
        assert!(symmetric.try_project(10.0, 10.0).is_none());
        assert!(proj.try_project(90.0, 0.0).is_none());
        assert!(proj.try_project(f64::NAN, 0.0).is_none());
        assert!(proj.try_unproject(f64::INFINITY, 0.0).is_none());
    }

    #[test]
    fn geohash_rejects_non_ascii_empty_and_out_of_range_precision() {
        assert_eq!(geohash_encode(0.0, 0.0, 0), Err(GeoGridError::InvalidResolution));
        assert_eq!(geohash_encode(0.0, 0.0, 13), Err(GeoGridError::InvalidResolution));
        assert_eq!(geohash_decode(""), Err(GeoGridError::InvalidGeohashInput));
        assert_eq!(geohash_decode("0123456789abc"), Err(GeoGridError::InvalidGeohashInput));
        // '\u{0130}' truncates to 0x30 ('0') via `as u8` and must be rejected.
        assert_eq!(geohash_decode("\u{0130}"), Err(GeoGridError::InvalidGeohashInput));
        assert_eq!(geohash_decode("a"), Err(GeoGridError::InvalidGeohashInput));
        for p in 1..=12 {
            let h = geohash_encode(37.7749, -122.4194, p).unwrap();
            assert_eq!(h.len(), p);
            let (dlat, dlon) = geohash_decode(&h).unwrap();
            assert!(dlat.is_finite() && dlon.is_finite());
        }
    }

    #[test]
    fn scarcity_density_edge_cases_documented() {
        // Documents current behavior: area <= 0 and NaN both classify as Dense; Inf classifies as Sparse.
        assert_eq!(DataDensity::classify(0, 0.0), DataDensity::Dense);
        assert_eq!(DataDensity::classify(0, -1.0), DataDensity::Dense);
        assert_eq!(DataDensity::classify(0, f64::NAN), DataDensity::Dense);
        assert_eq!(DataDensity::classify(0, f64::INFINITY), DataDensity::Sparse);
        assert_eq!(DataDensity::classify(0, 1_000.0), DataDensity::Sparse);
    }
}
