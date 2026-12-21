use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, Timelike, Utc};

use crate::error::ExecutionError;
use crate::types::{ContainerStep, ModelOutput, ModelRunSpec, PreparedInputs};

use super::gfs_fetch::{GfsCycle, GfsDomain, GfsFetchConfig, fetch_gfs_data};

const DEFAULT_START: (i32, u32, u32, u32) = (2026, 1, 1, 0);

/// Longest supported forecast horizon. Mirrors the forecast artifact manifest
/// contract (`ForecastArtifactManifest::validate`: horizon_hours in 1..=720)
/// so an execution request can never ask for work its result could not be
/// published under.
pub const MAX_RUN_HORIZON_HOURS: u32 = 720;
/// Shortest supported forecast horizon (same manifest contract).
pub const MIN_RUN_HORIZON_HOURS: u32 = 1;

/// Cheap, allocation-free validation of the work a run spec asks for. Runs
/// before any date arithmetic, directory creation, job launch or I/O.
///
/// Rejects a horizon outside `1..=720` and any explicit `forecast_hours`
/// entry (within the scanned prefix) that is a non-`u32`-representable or
/// out-of-range integer. Non-integer entries keep being ignored and arrays
/// longer than `MAX_EXPLICIT_FORECAST_HOURS` keep being truncated (existing,
/// characterized behavior).
pub fn validate_run_limits(spec: &ModelRunSpec) -> Result<(), ExecutionError> {
    if !(MIN_RUN_HORIZON_HOURS..=MAX_RUN_HORIZON_HOURS).contains(&spec.horizon_hours) {
        return Err(ExecutionError::InvalidSpec(format!(
            "horizon_hours must be between {MIN_RUN_HORIZON_HOURS} and {MAX_RUN_HORIZON_HOURS}"
        )));
    }
    if let Some(hours) = spec.params.get("forecast_hours").and_then(|v| v.as_array()) {
        for value in hours.iter().take(MAX_EXPLICIT_FORECAST_HOURS) {
            if let Some(h) = value.as_u64() {
                if h > u64::from(MAX_RUN_HORIZON_HOURS) {
                    return Err(ExecutionError::InvalidSpec(format!(
                        "forecast_hours entry exceeds {MAX_RUN_HORIZON_HOURS}"
                    )));
                }
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhysicsSuite {
    Tropical,
    Midlatitude,
    HighRes,
    Fire,
}

#[derive(Debug, Clone)]
pub struct WrfDomainConfig {
    pub west_east: u32,
    pub south_north: u32,
    pub dx_meters: f64,
    pub dy_meters: f64,
    pub center_lat: f64,
    pub center_lon: f64,
    pub start_time: NaiveDateTime,
    pub end_time: NaiveDateTime,
    pub physics_suite: PhysicsSuite,
}

pub fn domain_config_from_spec(
    spec: &ModelRunSpec,
    default_suite: PhysicsSuite,
) -> Result<WrfDomainConfig, ExecutionError> {
    validate_run_limits(spec)?;
    let p = &spec.params;

    let west_east = p
        .get("e_we")
        .or_else(|| p.get("west_east"))
        .and_then(|v| v.as_u64())
        .unwrap_or(100) as u32;
    let south_north = p
        .get("e_sn")
        .or_else(|| p.get("south_north"))
        .and_then(|v| v.as_u64())
        .unwrap_or(100) as u32;

    let dx_meters = p
        .get("dx_meters")
        .or_else(|| p.get("dx"))
        .and_then(|v| v.as_f64())
        .unwrap_or(3000.0);
    let dy_meters = p
        .get("dy_meters")
        .or_else(|| p.get("dy"))
        .and_then(|v| v.as_f64())
        .unwrap_or(dx_meters);
    let rendered_dx = format!("{dx_meters:.0}");
    let rendered_dy = format!("{dy_meters:.0}");
    if !dx_meters.is_finite()
        || dx_meters <= 0.0
        || rendered_dx == "0"
        || rendered_dx == "-0"
    {
        return Err(ExecutionError::Model(format!(
            "invalid grid spacing dx_meters={dx_meters}: must be finite, positive, and render >= 1 m"
        )));
    }
    if !dy_meters.is_finite()
        || dy_meters <= 0.0
        || rendered_dy == "0"
        || rendered_dy == "-0"
    {
        return Err(ExecutionError::Model(format!(
            "invalid grid spacing dy_meters={dy_meters}: must be finite, positive, and render >= 1 m"
        )));
    }

    let center_lat = p
        .get("center_lat")
        .or_else(|| p.get("lat"))
        .and_then(|v| v.as_f64())
        .unwrap_or(39.5)
        .clamp(-90.0, 90.0);

    let center_lon = p
        .get("center_lon")
        .or_else(|| p.get("lon"))
        .and_then(|v| v.as_f64())
        .unwrap_or(-98.35)
        .clamp(-180.0, 180.0);

    let start_time = parse_start_time(spec)?;
    let end_time = Duration::try_hours(i64::from(spec.horizon_hours))
        .and_then(|d| start_time.checked_add_signed(d))
        .ok_or_else(|| {
            ExecutionError::InvalidSpec("start_time + horizon_hours overflows the calendar".to_string())
        })?;

    let physics_suite = parse_physics_suite(p).unwrap_or(default_suite);

    Ok(WrfDomainConfig {
        west_east,
        south_north,
        dx_meters,
        dy_meters,
        center_lat,
        center_lon,
        start_time,
        end_time,
        physics_suite,
    })
}

pub fn generate_namelist(config: &WrfDomainConfig) -> String {
    let run_hours = (config.end_time - config.start_time).num_hours().max(0);

    let (mp_physics, ra_lw_physics, ra_sw_physics, cu_physics, sf_surface_physics, bl_pbl_physics) =
        match config.physics_suite {
            PhysicsSuite::Tropical => (6, 4, 4, 1, 2, 1),
            PhysicsSuite::Midlatitude => (8, 4, 4, 5, 2, 1),
            PhysicsSuite::HighRes => (10, 4, 4, 0, 2, 1),
            PhysicsSuite::Fire => (2, 4, 4, 0, 2, 2),
        };

    format!(
        r#"&time_control
 run_hours = {run_hours},
 start_year = {start_year},
 start_month = {start_month:02},
 start_day = {start_day:02},
 start_hour = {start_hour:02},
 end_year = {end_year},
 end_month = {end_month:02},
 end_day = {end_day:02},
 end_hour = {end_hour:02},
 interval_seconds = 10800,
 history_interval = 60,
 frames_per_outfile = 1000,
 io_form_history = 2,
 io_form_input = 2,
 io_form_boundary = 2,
/
&domains
 max_dom = 1,
 e_we = {west_east},
 e_sn = {south_north},
 e_vert = 40,
 dx = {dx:.0},
 dy = {dy:.0},
 num_metgrid_levels = 34,
/
&physics
 mp_physics = {mp_physics},
 ra_lw_physics = {ra_lw_physics},
 ra_sw_physics = {ra_sw_physics},
 sf_sfclay_physics = 1,
 sf_surface_physics = {sf_surface_physics},
 bl_pbl_physics = {bl_pbl_physics},
 cu_physics = {cu_physics},
/
&dynamics
 w_damping = 0,
 diff_opt = 1,
 km_opt = 4,
 diff_6th_opt = 0,
 base_temp = 290.,
 damp_opt = 0,
/
"#,
        run_hours = run_hours,
        start_year = config.start_time.year(),
        start_month = config.start_time.month(),
        start_day = config.start_time.day(),
        start_hour = config.start_time.hour(),
        end_year = config.end_time.year(),
        end_month = config.end_time.month(),
        end_day = config.end_time.day(),
        end_hour = config.end_time.hour(),
        west_east = config.west_east,
        south_north = config.south_north,
        dx = config.dx_meters,
        dy = config.dy_meters,
        mp_physics = mp_physics,
        ra_lw_physics = ra_lw_physics,
        ra_sw_physics = ra_sw_physics,
        sf_surface_physics = sf_surface_physics,
        bl_pbl_physics = bl_pbl_physics,
        cu_physics = cu_physics,
    )
}

pub fn generate_namelist_wps(config: &WrfDomainConfig) -> String {
    let truelat1 = (config.center_lat - 5.0).clamp(-90.0, 90.0);
    let truelat2 = (config.center_lat + 5.0).clamp(-90.0, 90.0);
    let stand_lon = config.center_lon.clamp(-180.0, 180.0);

    format!(
        r#"&share
 wrf_core = 'ARW',
 max_dom = 1,
 start_date = '{start}',
 end_date = '{end}',
 interval_seconds = 10800,
/
&geogrid
 parent_id = 1,
 parent_grid_ratio = 1,
 i_parent_start = 1,
 j_parent_start = 1,
 e_we = {west_east},
 e_sn = {south_north},
 geog_data_res = 'default',
 dx = {dx:.0},
 dy = {dy:.0},
 map_proj = 'lambert',
 ref_lat = {center_lat:.4},
 ref_lon = {center_lon:.4},
 truelat1 = {truelat1:.4},
 truelat2 = {truelat2:.4},
 stand_lon = {stand_lon:.4},
/
&ungrib
 out_format = 'WPS',
 prefix = 'FILE',
/
&metgrid
 fg_name = 'FILE',
 io_form_metgrid = 2,
/
"#,
        start = format_wrf_datetime(config.start_time),
        end = format_wrf_datetime(config.end_time),
        west_east = config.west_east,
        south_north = config.south_north,
        dx = config.dx_meters,
        dy = config.dy_meters,
        center_lat = config.center_lat,
        center_lon = config.center_lon,
        truelat1 = truelat1,
        truelat2 = truelat2,
        stand_lon = stand_lon,
    )
}

pub async fn prepare_wrf_inputs(
    spec: &ModelRunSpec,
    work_dir: &str,
    config: &WrfDomainConfig,
    namelist_input: &str,
    namelist_wps: &str,
    gfs_endpoint: &str,
    extra_env: Vec<String>,
) -> Result<PreparedInputs, ExecutionError> {
    validate_run_limits(spec)?;
    let run_dir = format!("{work_dir}/run");
    let output_dir = format!("{work_dir}/output");
    let gfs_dir = format!("{run_dir}/gfs");

    tokio::fs::create_dir_all(&run_dir)
        .await
        .map_err(|e| ExecutionError::Model(format!("failed to create run dir: {e}")))?;
    tokio::fs::create_dir_all(&output_dir)
        .await
        .map_err(|e| ExecutionError::Model(format!("failed to create output dir: {e}")))?;
    tokio::fs::create_dir_all(&gfs_dir)
        .await
        .map_err(|e| ExecutionError::Model(format!("failed to create gfs dir: {e}")))?;

    tokio::fs::write(format!("{run_dir}/namelist.input"), namelist_input)
        .await
        .map_err(|e| ExecutionError::Model(format!("failed to write namelist.input: {e}")))?;

    tokio::fs::write(format!("{run_dir}/namelist.wps"), namelist_wps)
        .await
        .map_err(|e| ExecutionError::Model(format!("failed to write namelist.wps: {e}")))?;

    if !spec
        .params
        .get("skip_gfs_fetch")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        let cycle_date = config.start_time.date();
        let cycle_hour = config
            .start_time
            .hour()
            .checked_div(6)
            .unwrap_or(0)
            .saturating_mul(6);
        let cycle = GfsCycle::from_hour(cycle_hour);

        let forecast_hours = parse_forecast_hours(spec)?;
        let domain = build_gfs_domain(config);

        let fetch_cfg = GfsFetchConfig {
            gfs_endpoint: gfs_endpoint.to_string(),
            cycle_date,
            cycle,
            forecast_hours,
            domain,
            output_dir: std::path::PathBuf::from(&gfs_dir),
        };

        fetch_gfs_data(&fetch_cfg).await?;
    }

    let mut env = vec![
        format!("WRF_REGION={}", spec.region),
        format!("WRF_HORIZON={}", spec.horizon_hours),
        format!("WRF_START={}", format_wrf_datetime(config.start_time)),
        format!("WRF_END={}", format_wrf_datetime(config.end_time)),
    ];
    env.extend(extra_env);

    Ok(PreparedInputs {
        steps: vec![
            ContainerStep {
                name: "geogrid.exe".to_string(),
                cmd: vec![
                    "sh".to_string(),
                    "-lc".to_string(),
                    "cd /wrf/run && geogrid.exe".to_string(),
                ],
            },
            ContainerStep {
                name: "ungrib.exe".to_string(),
                cmd: vec![
                    "sh".to_string(),
                    "-lc".to_string(),
                    "cd /wrf/run && ungrib.exe".to_string(),
                ],
            },
            ContainerStep {
                name: "metgrid.exe".to_string(),
                cmd: vec![
                    "sh".to_string(),
                    "-lc".to_string(),
                    "cd /wrf/run && metgrid.exe".to_string(),
                ],
            },
            ContainerStep {
                name: "real.exe".to_string(),
                cmd: vec![
                    "sh".to_string(),
                    "-lc".to_string(),
                    "cd /wrf/run && real.exe".to_string(),
                ],
            },
            ContainerStep {
                name: "wrf.exe".to_string(),
                cmd: vec![
                    "sh".to_string(),
                    "-lc".to_string(),
                    "cd /wrf/run && wrf.exe".to_string(),
                ],
            },
        ],
        binds: vec![
            format!("{run_dir}:/wrf/run:rw"),
            format!("{output_dir}:/data/output:rw"),
        ],
        env,
    })
}

pub async fn extract_wrf_outputs(
    work_dir: &str,
    logs: &str,
    model_label: &str,
    variables: Vec<String>,
) -> Result<ModelOutput, ExecutionError> {
    let output_dir = std::path::PathBuf::from(format!("{work_dir}/output"));
    let run_dir = std::path::PathBuf::from(format!("{work_dir}/run"));

    let requested = variables.iter().map(String::as_str).collect::<Vec<_>>();

    let parsed = super::netcdf_parse::extract_wrf_outputs(&output_dir, &requested)
        .or_else(|_| super::netcdf_parse::extract_wrf_outputs(&run_dir, &requested));

    let mut output_paths = Vec::new();
    let mut total_size: u64 = 0;

    for dir in [&output_dir, &run_dir] {
        let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
            continue;
        };

        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with("wrfout_d01") {
                continue;
            }

            let Ok(meta) = entry.metadata().await else {
                continue;
            };

            total_size = total_size.saturating_add(meta.len());
            output_paths.push(entry.path().to_string_lossy().to_string());
        }
    }

    output_paths.sort();
    output_paths.dedup();

    if output_paths.is_empty() && (logs.contains("ERROR") || logs.contains("FATAL")) {
        return Err(ExecutionError::OutputParsing(format!(
            "{} run failed. Logs: {}",
            model_label,
            &logs[..logs.len().min(500)]
        )));
    }

    let mut hasher = blake3::Hasher::new();
    for path in &output_paths {
        if let Ok(data) = tokio::fs::read(path).await {
            hasher.update(&data);
        }
    }
    if output_paths.is_empty() {
        hasher.update(logs.as_bytes());
    }

    let variables = match parsed {
        Ok(parsed) => {
            let mut keys = parsed.variables.keys().cloned().collect::<Vec<_>>();
            keys.sort();
            keys
        },
        Err(_) => {
            let mut fallback = variables;
            fallback.sort();
            fallback
        },
    };

    Ok(ModelOutput {
        output_hash: hasher.finalize().to_hex().to_string(),
        variables,
        output_size_bytes: total_size,
        output_paths,
    })
}

pub fn format_wrf_datetime(ts: NaiveDateTime) -> String {
    ts.format("%Y-%m-%d_%H:%M:%S").to_string()
}

fn parse_start_time(spec: &ModelRunSpec) -> Result<NaiveDateTime, ExecutionError> {
    if let Some(start) = spec.params.get("start_time").and_then(|v| v.as_str()) {
        return NaiveDateTime::parse_from_str(start, "%Y-%m-%d_%H:%M:%S").map_err(|e| {
            ExecutionError::Model(format!(
                "invalid start_time '{start}': expected YYYY-MM-DD_HH:MM:SS ({e})"
            ))
        });
    }

    let start_year = match spec.params.get("start_year") {
        Some(v) => {
            let raw = v.as_i64().ok_or_else(|| {
                ExecutionError::Model(format!("invalid start_year {v}: expected integer"))
            })?;
            i32::try_from(raw).map_err(|_| {
                ExecutionError::Model(format!("start_year {raw} out of range"))
            })?
        },
        None => DEFAULT_START.0,
    };
    let start_month = match spec.params.get("start_month") {
        Some(v) => {
            let raw = v.as_u64().ok_or_else(|| {
                ExecutionError::Model(format!("invalid start_month {v}: expected unsigned integer"))
            })?;
            u32::try_from(raw).map_err(|_| {
                ExecutionError::Model(format!("start_month {raw} out of range"))
            })?
        },
        None => DEFAULT_START.1,
    };
    let start_day = match spec.params.get("start_day") {
        Some(v) => {
            let raw = v.as_u64().ok_or_else(|| {
                ExecutionError::Model(format!("invalid start_day {v}: expected unsigned integer"))
            })?;
            u32::try_from(raw).map_err(|_| {
                ExecutionError::Model(format!("start_day {raw} out of range"))
            })?
        },
        None => DEFAULT_START.2,
    };
    let start_hour = match spec.params.get("start_hour") {
        Some(v) => {
            let raw = v.as_u64().ok_or_else(|| {
                ExecutionError::Model(format!("invalid start_hour {v}: expected unsigned integer"))
            })?;
            u32::try_from(raw).map_err(|_| {
                ExecutionError::Model(format!("start_hour {raw} out of range"))
            })?
        },
        None => DEFAULT_START.3,
    };

    let date = NaiveDate::from_ymd_opt(start_year, start_month, start_day).ok_or_else(|| {
        ExecutionError::Model(format!(
            "invalid start date components: year={start_year}, month={start_month}, day={start_day}"
        ))
    })?;

    date.and_hms_opt(start_hour, 0, 0).ok_or_else(|| {
        ExecutionError::Model(format!("invalid start hour: {start_hour}; expected 0..23"))
    })
}

// Forecast inputs may originate in a decoded run specification. Bound both the
// scan and the allocation: a long JSON array must not turn into an unbounded
// allocation in the execution worker.
const MAX_EXPLICIT_FORECAST_HOURS: usize = 256;

fn parse_forecast_hours(spec: &ModelRunSpec) -> Result<Vec<u32>, ExecutionError> {
    // Validate first: nothing below can loop or allocate past 720 hours.
    validate_run_limits(spec)?;

    if let Some(hours) = spec.params.get("forecast_hours").and_then(|v| v.as_array()) {
        let mut values = Vec::new();
        for value in hours.iter().take(MAX_EXPLICIT_FORECAST_HOURS) {
            if let Some(hour) = value.as_u64() {
                // validate_run_limits guarantees hour <= 720; convert checked anyway.
                let hour = u32::try_from(hour).map_err(|_| {
                    ExecutionError::InvalidSpec("forecast_hours entry is not a u32".to_string())
                })?;
                values.push(hour);
            }
        }
        values.sort_unstable();
        values.dedup();
        if !values.is_empty() {
            return Ok(values);
        }
    }

    let horizon = spec.horizon_hours; // 1..=720 after validation
    let mut out = Vec::new();
    let mut h = 0_u32;
    while h <= horizon {
        out.push(h);
        h = match h.checked_add(3) {
            Some(next) => next,
            None => break,
        };
    }
    if out.last().copied() != Some(horizon) {
        out.push(horizon);
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

fn parse_physics_suite(params: &serde_json::Value) -> Option<PhysicsSuite> {
    let s = params.get("physics_suite")?.as_str()?.to_ascii_lowercase();
    match s.as_str() {
        "tropical" => Some(PhysicsSuite::Tropical),
        "midlatitude" => Some(PhysicsSuite::Midlatitude),
        "highres" | "high_res" => Some(PhysicsSuite::HighRes),
        "fire" => Some(PhysicsSuite::Fire),
        _ => None,
    }
}

fn build_gfs_domain(config: &WrfDomainConfig) -> GfsDomain {
    // Rough geographic footprint from domain center and point spacing.
    let km_per_degree_lat = 111.0;
    let half_width_km = (config.west_east as f64 * config.dx_meters) / 2000.0;
    let half_height_km = (config.south_north as f64 * config.dy_meters) / 2000.0;

    let lat_delta = (half_height_km / km_per_degree_lat).max(0.5);
    let cos_lat = config.center_lat.to_radians().cos().abs().max(0.2);
    let lon_delta = (half_width_km / (km_per_degree_lat * cos_lat)).max(0.5);

    GfsDomain {
        leftlon: (config.center_lon - lon_delta).clamp(-180.0, 180.0),
        rightlon: (config.center_lon + lon_delta).clamp(-180.0, 180.0),
        toplat: (config.center_lat + lat_delta).clamp(-90.0, 90.0),
        bottomlat: (config.center_lat - lat_delta).clamp(-90.0, 90.0),
    }
}

pub fn now_utc_naive() -> NaiveDateTime {
    Utc::now().naive_utc()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ResourceLimits;

    fn sample_spec() -> ModelRunSpec {
        ModelRunSpec {
            run_id: "run-1".to_string(),
            model_id: "wrf-nano".to_string(),
            region: "us-east".to_string(),
            horizon_hours: 6,
            resource_limits: ResourceLimits::default(),
            params: serde_json::json!({
                "start_year": 2026,
                "start_month": 1,
                "start_day": 30,
                "start_hour": 12,
                "e_we": 10,
                "e_sn": 10,
                "skip_gfs_fetch": true,
            }),
        }
    }

    #[test]
    fn domain_config_rolls_end_time() {
        let spec = sample_spec();
        let config = domain_config_from_spec(&spec, PhysicsSuite::Midlatitude).unwrap();
        assert_eq!(config.end_time.year(), 2026);
        assert_eq!(config.end_time.month(), 1);
        assert_eq!(config.end_time.day(), 30);
        assert_eq!(config.end_time.hour(), 18);
    }

    #[test]
    fn namelist_contains_required_sections() {
        let spec = sample_spec();
        let config = domain_config_from_spec(&spec, PhysicsSuite::Midlatitude).unwrap();
        let nl = generate_namelist(&config);

        assert!(nl.contains("&time_control"));
        assert!(nl.contains("&domains"));
        assert!(nl.contains("&physics"));
        assert!(nl.contains("&dynamics"));
        assert!(nl.contains("start_year = 2026"));
    }

    #[test]
    fn namelist_wps_contains_dates_and_projection() {
        let spec = sample_spec();
        let config = domain_config_from_spec(&spec, PhysicsSuite::HighRes).unwrap();
        let wps = generate_namelist_wps(&config);

        assert!(wps.contains("&share"));
        assert!(wps.contains("&geogrid"));
        assert!(wps.contains("map_proj = 'lambert'"));
        assert!(wps.contains("2026-01-30_12:00:00"));
        assert!(wps.contains("2026-01-30_18:00:00"));
    }

    #[test]
    fn parse_forecast_hours_defaults_to_3h_steps() {
        let mut spec = sample_spec();
        spec.horizon_hours = 10;
        spec.params = serde_json::json!({});

        let hours = parse_forecast_hours(&spec).unwrap();
        assert_eq!(hours, vec![0, 3, 6, 9, 10]);
    }

    #[test]
    fn parse_forecast_hours_bounds_decoded_array_allocation() {
        let mut spec = sample_spec();
        spec.params = serde_json::json!({
            "forecast_hours": (0..(MAX_EXPLICIT_FORECAST_HOURS + 10)).collect::<Vec<_>>()
        });

        let hours = parse_forecast_hours(&spec).unwrap();
        assert_eq!(hours.len(), MAX_EXPLICIT_FORECAST_HOURS);
        assert_eq!(hours.first(), Some(&0));
        assert_eq!(hours.last(), Some(&((MAX_EXPLICIT_FORECAST_HOURS - 1) as u32)));
    }


    // ---- bound forecast work before execution ----

    fn spec_with(horizon: u32, params: serde_json::Value) -> ModelRunSpec {
        let mut s = sample_spec();
        s.horizon_hours = horizon;
        s.params = params;
        s
    }

    fn base_params() -> serde_json::Value {
        serde_json::json!({"start_year":2026,"start_month":1,"start_day":30,"start_hour":12,"skip_gfs_fetch":true})
    }

    #[test]
    fn horizon_bounds_min_last_valid_first_invalid() {
        for ok in [1u32, 6, 719, 720] {
            let spec = spec_with(ok, base_params());
            domain_config_from_spec(&spec, PhysicsSuite::Midlatitude)
                .unwrap_or_else(|e| panic!("horizon {ok} must be accepted: {e}"));
        }
        for bad in [0u32, 721, 100_000, u32::MAX / 2, u32::MAX - 1, u32::MAX] {
            let spec = spec_with(bad, base_params());
            let err = domain_config_from_spec(&spec, PhysicsSuite::Midlatitude)
                .expect_err(&format!("horizon {bad} must be rejected"));
            assert!(matches!(err, ExecutionError::InvalidSpec(_)), "{err:?}");
        }
    }

    #[test]
    fn explicit_hours_out_of_range_or_oversized_are_rejected_not_narrowed() {
        for bad in [
            serde_json::json!([721]),
            serde_json::json!([0, 6, 4294967296u64 + 6]), // would narrow to 6
            serde_json::json!([u64::MAX]),
        ] {
            let mut p = base_params();
            p["forecast_hours"] = bad.clone();
            let spec = spec_with(24, p);
            let err = domain_config_from_spec(&spec, PhysicsSuite::Midlatitude)
                .expect_err(&format!("{bad} must be rejected"));
            assert!(matches!(err, ExecutionError::InvalidSpec(_)), "{err:?}");
        }
    }

    #[test]
    fn explicit_hours_valid_schedule_is_sorted_unique_and_unchanged() {
        let mut p = base_params();
        p["forecast_hours"] = serde_json::json!([12, 0, 6, 6, 720, 12]);
        let spec = spec_with(24, p);
        domain_config_from_spec(&spec, PhysicsSuite::Midlatitude).unwrap();
        assert_eq!(parse_forecast_hours(&spec).unwrap(), vec![0, 6, 12, 720]);
    }

    #[test]
    fn fallback_schedule_at_bounds_keeps_terminal_hour() {
        let spec = spec_with(1, serde_json::json!({}));
        assert_eq!(parse_forecast_hours(&spec).unwrap(), vec![0, 1]);
        let spec = spec_with(720, serde_json::json!({}));
        let h = parse_forecast_hours(&spec).unwrap();
        assert_eq!(h.len(), 241);
        assert_eq!(h.first(), Some(&0));
        assert_eq!(h.last(), Some(&720));
        assert!(h.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn parse_forecast_hours_rejects_unbounded_horizon_without_looping() {
        // Must return promptly with a typed error, not scan/allocate ~u32::MAX/3 hours.
        for bad in [721u32, u32::MAX - 2, u32::MAX - 1, u32::MAX] {
            let spec = spec_with(bad, serde_json::json!({}));
            assert!(matches!(
                parse_forecast_hours(&spec),
                Err(ExecutionError::InvalidSpec(_))
            ));
        }
    }

    #[test]
    fn calendar_overflow_is_a_typed_error_not_a_panic() {
        // Max chrono date + a valid horizon would overflow. Use a start the
        // parser accepts but near the representable end of NaiveDate.
        let mut p = base_params();
        p["start_year"] = serde_json::json!(262142);
        p["start_month"] = serde_json::json!(12);
        p["start_day"] = serde_json::json!(31);
        p["start_hour"] = serde_json::json!(23);
        let spec = spec_with(720, p);
        match domain_config_from_spec(&spec, PhysicsSuite::Midlatitude) {
            Err(ExecutionError::InvalidSpec(_)) | Err(ExecutionError::Model(_)) => {},
            other => panic!("expected typed error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn prepare_rejects_invalid_spec_before_touching_the_filesystem() {
        let ok_spec = sample_spec();
        let config = domain_config_from_spec(&ok_spec, PhysicsSuite::Midlatitude).unwrap();
        let mut bad = sample_spec();
        bad.horizon_hours = u32::MAX;
        let tmp = tempfile::tempdir().unwrap();
        let err = prepare_wrf_inputs(
            &bad,
            tmp.path().to_string_lossy().as_ref(),
            &config,
            "nl",
            "wps",
            "https://example.invalid/gfs",
            vec![],
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ExecutionError::InvalidSpec(_)), "{err:?}");
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0, "no dirs/files may be created");
    }

    #[tokio::test]
    async fn prepare_wrf_inputs_writes_files_and_steps() {
        let spec = sample_spec();
        let config = domain_config_from_spec(&spec, PhysicsSuite::Midlatitude).unwrap();
        let nl = generate_namelist(&config);
        let wps = generate_namelist_wps(&config);

        let tmp = tempfile::tempdir().unwrap();
        let prepared = prepare_wrf_inputs(
            &spec,
            tmp.path().to_string_lossy().as_ref(),
            &config,
            &nl,
            &wps,
            "https://example.invalid/gfs",
            vec!["EXTRA=1".to_string()],
        )
        .await
        .unwrap();

        assert_eq!(prepared.steps.len(), 5);
        assert_eq!(prepared.steps[0].name, "geogrid.exe");
        assert_eq!(prepared.steps[4].name, "wrf.exe");
        assert!(prepared.env.iter().any(|e| e == "EXTRA=1"));

        let run = tmp.path().join("run");
        assert!(run.join("namelist.input").exists());
        assert!(run.join("namelist.wps").exists());
    }

    #[test]
    fn gfs_domain_is_bounded() {
        let config = WrfDomainConfig {
            west_east: 200,
            south_north: 200,
            dx_meters: 3000.0,
            dy_meters: 3000.0,
            center_lat: 37.0,
            center_lon: -122.0,
            start_time: now_utc_naive(),
            end_time: now_utc_naive() + Duration::hours(1),
            physics_suite: PhysicsSuite::Midlatitude,
        };

        let domain = build_gfs_domain(&config);
        assert!(domain.leftlon < domain.rightlon);
        assert!(domain.bottomlat < domain.toplat);
        assert!(domain.leftlon >= -180.0);
        assert!(domain.rightlon <= 180.0);
    }

    #[test]
    fn leap_day_and_year_rollover_reconcile_between_namelist_and_wps() {
        for (start, expected_end) in [
            ("2024-02-28_18:00:00", "2024-02-29_06:00:00"),
            ("2025-12-31_18:00:00", "2026-01-01_06:00:00"),
        ] {
            let mut spec = sample_spec();
            spec.horizon_hours = 12;
            spec.params = serde_json::json!({
                "start_time": start,
                "skip_gfs_fetch": true,
            });
            let cfg = domain_config_from_spec(&spec, PhysicsSuite::Midlatitude).unwrap();
            let nl = generate_namelist(&cfg);
            let wps = generate_namelist_wps(&cfg);
            assert!(nl.contains("run_hours = 12,"));
            assert!(wps.contains(&format!("start_date = '{start}'")));
            assert!(wps.contains(&format!("end_date = '{expected_end}'")));
        }
    }

    #[test]
    fn invalid_and_sub_half_meter_grid_spacing_rejected() {
        for key in ["dx_meters", "dy_meters"] {
            for bad in [0.0, -100.0, -0.1, 0.4, 0.5] {
                let mut spec = sample_spec();
                let mut params = serde_json::Map::new();
                params.insert(key.into(), serde_json::json!(bad));
                spec.params = serde_json::Value::Object(params);
                assert!(
                    domain_config_from_spec(&spec, PhysicsSuite::Midlatitude).is_err(),
                    "expected {key}={bad} to fail (round-half-to-even at 0.5 renders 0)"
                );
            }
        }
        // First value above the 0.5 tie renders as 1 in both namelist.input and namelist.wps.
        let mut spec_ok = sample_spec();
        spec_ok.params = serde_json::json!({"dx_meters": 0.51, "dy_meters": 0.51});
        let cfg_ok = domain_config_from_spec(&spec_ok, PhysicsSuite::Midlatitude).unwrap();
        let nl = generate_namelist(&cfg_ok);
        let wps = generate_namelist_wps(&cfg_ok);
        assert!(nl.contains("dx = 1,") && nl.contains("dy = 1,"));
        assert!(wps.contains("dx = 1,") && wps.contains("dy = 1,"));
        // Note: serde_json::json!(NaN/Inf) produces JSON null, treated as omitted default.
        let mut omitted = sample_spec();
        omitted.params = serde_json::json!({});
        let cfg = domain_config_from_spec(&omitted, PhysicsSuite::Midlatitude).unwrap();
        assert_eq!(cfg.dx_meters, 3000.0);
        assert_eq!(cfg.dy_meters, 3000.0);
    }

    #[test]
    fn non_hour_aligned_start_time_and_physics_suites_documented() {
        let mut spec = sample_spec();
        spec.params = serde_json::json!({
            "start_time": "2026-03-10_12:30:00",
        });
        let cfg = domain_config_from_spec(&spec, PhysicsSuite::Midlatitude).unwrap();
        let nl = generate_namelist(&cfg);
        let wps = generate_namelist_wps(&cfg);
        assert!(wps.contains("2026-03-10_12:30:00"));
        assert!(!nl.contains("start_minute"));

        for (suite, mp, cu) in [
            (PhysicsSuite::Tropical, 6, 1),
            (PhysicsSuite::Midlatitude, 8, 5),
            (PhysicsSuite::HighRes, 10, 0),
            (PhysicsSuite::Fire, 2, 0),
        ] {
            let mut s = sample_spec();
            s.params = serde_json::json!({});
            let c = domain_config_from_spec(&s, suite).unwrap();
            let out = generate_namelist(&c);
            assert!(out.contains(&format!("mp_physics = {mp},")));
            assert!(out.contains(&format!("cu_physics = {cu},")));
        }
    }

    #[test]
    fn parse_start_time_rejects_narrowing_negative_and_handles_leap_and_defaults() {
        let mut s = sample_spec();
        s.params = serde_json::json!({});
        let def = parse_start_time(&s).unwrap();
        assert_eq!((def.year(), def.month(), def.day(), def.hour()), (2026, 1, 1, 0));

        // Leap date accepted; non-leap Feb 29 rejected.
        s.params = serde_json::json!({"start_year": 2024, "start_month": 2, "start_day": 29, "start_hour": 18});
        let leap = parse_start_time(&s).unwrap();
        assert_eq!((leap.year(), leap.month(), leap.day(), leap.hour()), (2024, 2, 29, 18));
        s.params = serde_json::json!({"start_year": 2026, "start_month": 2, "start_day": 29, "start_hour": 0});
        assert!(parse_start_time(&s).is_err());

        // Huge numbers that would truncate to valid values via `as u32` / `as i32` MUST fail.
        let alias_month = (1_u64 << 32) + 1;
        s.params = serde_json::json!({"start_year": 2026, "start_month": alias_month, "start_day": 1, "start_hour": 0});
        assert!(parse_start_time(&s).is_err());
        let alias_year = (1_i64 << 32) + 2026;
        s.params = serde_json::json!({"start_year": alias_year, "start_month": 1, "start_day": 1, "start_hour": 0});
        assert!(parse_start_time(&s).is_err());
        s.params = serde_json::json!({"start_year": 2026, "start_month": -1, "start_day": 1, "start_hour": 0});
        assert!(parse_start_time(&s).is_err());
        s.params = serde_json::json!({"start_year": 2026, "start_month": 1, "start_day": (1_u64 << 32) + 1, "start_hour": 0});
        assert!(parse_start_time(&s).is_err());
        s.params = serde_json::json!({"start_year": 2026, "start_month": 1, "start_day": 1, "start_hour": (1_u64 << 32) + 6});
        assert!(parse_start_time(&s).is_err());
    }
}
