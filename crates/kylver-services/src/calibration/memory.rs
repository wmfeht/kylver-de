// SPDX-License-Identifier: MIT

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use super::{
    ArgyllToolStatus, CalibrationCancelToken, CalibrationError, CalibrationFuture,
    CalibrationTransport, CcssEntry, CollinkRequest, CollinkResult, ColprofRequest,
    SensorProbeResult, SpotMeasureRequest, SpotReading, append_icm_extension,
};

#[derive(Debug, Default)]
pub struct InMemoryCalibrationTransport {
    state: Mutex<InMemoryCalibrationState>,
}

#[derive(Debug, Default)]
struct InMemoryCalibrationState {
    tools: ArgyllToolStatus,
    sensor: SensorProbeResult,
    ccss: Vec<CcssEntry>,
    readings: VecDeque<SpotReading>,
    default_reading: Option<SpotReading>,
    op_delay: Duration,
    forced_error: Option<CalibrationError>,
    spot_calls: Vec<SpotMeasureRequest>,
    colprof_calls: Vec<ColprofRequest>,
    collink_calls: Vec<CollinkRequest>,
    collink_lut_size: usize,
}

impl InMemoryCalibrationTransport {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_tools(self, tools: ArgyllToolStatus) -> Self {
        self.lock().tools = tools;
        self
    }

    #[must_use]
    pub fn with_sensor(self, sensor: SensorProbeResult) -> Self {
        self.lock().sensor = sensor;
        self
    }

    #[must_use]
    pub fn with_ccss(self, ccss: Vec<CcssEntry>) -> Self {
        self.lock().ccss = ccss;
        self
    }

    #[must_use]
    pub fn with_readings(self, readings: impl IntoIterator<Item = SpotReading>) -> Self {
        self.lock().readings = readings.into_iter().collect();
        self
    }

    #[must_use]
    pub fn with_default_reading(self, reading: SpotReading) -> Self {
        self.lock().default_reading = Some(reading);
        self
    }

    #[must_use]
    pub fn with_delay(self, delay: Duration) -> Self {
        self.lock().op_delay = delay;
        self
    }

    #[must_use]
    pub fn with_error(self, error: CalibrationError) -> Self {
        self.lock().forced_error = Some(error);
        self
    }

    #[must_use]
    pub fn with_collink_lut_size(self, lut_size: usize) -> Self {
        self.lock().collink_lut_size = lut_size;
        self
    }

    #[must_use]
    pub fn spot_calls(&self) -> Vec<SpotMeasureRequest> {
        self.lock().spot_calls.clone()
    }

    #[must_use]
    pub fn colprof_calls(&self) -> Vec<ColprofRequest> {
        self.lock().colprof_calls.clone()
    }

    #[must_use]
    pub fn collink_calls(&self) -> Vec<CollinkRequest> {
        self.lock().collink_calls.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, InMemoryCalibrationState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn wait_or_cancel(
        &self,
        cancel: &CalibrationCancelToken,
    ) -> Result<Option<CalibrationError>, CalibrationError> {
        if cancel.is_cancelled() {
            return Err(CalibrationError::Cancelled);
        }
        let (delay, error) = {
            let guard = self.lock();
            (guard.op_delay, guard.forced_error.clone())
        };
        if !delay.is_zero() {
            tokio::select! {
                () = cancel.cancelled() => return Err(CalibrationError::Cancelled),
                () = tokio::time::sleep(delay) => {}
            }
        }
        if cancel.is_cancelled() {
            return Err(CalibrationError::Cancelled);
        }
        Ok(error)
    }
}

impl CalibrationTransport for InMemoryCalibrationTransport {
    fn probe_tools(&self) -> CalibrationFuture<'_, Result<ArgyllToolStatus, CalibrationError>> {
        Box::pin(async move {
            let guard = self.lock();
            if let Some(err) = guard.forced_error.clone() {
                return Err(err);
            }
            Ok(guard.tools.clone())
        })
    }

    fn probe_sensor(&self) -> CalibrationFuture<'_, Result<SensorProbeResult, CalibrationError>> {
        Box::pin(async move {
            let guard = self.lock();
            if let Some(err) = guard.forced_error.clone() {
                return Err(err);
            }
            Ok(guard.sensor.clone())
        })
    }

    fn list_ccss(&self) -> CalibrationFuture<'_, Result<Vec<CcssEntry>, CalibrationError>> {
        Box::pin(async move {
            let guard = self.lock();
            if let Some(err) = guard.forced_error.clone() {
                return Err(err);
            }
            Ok(guard.ccss.clone())
        })
    }

    fn measure_spot(
        &self,
        request: SpotMeasureRequest,
        cancel: CalibrationCancelToken,
    ) -> CalibrationFuture<'_, Result<SpotReading, CalibrationError>> {
        Box::pin(async move {
            if let Some(err) = self.wait_or_cancel(&cancel).await? {
                return Err(err);
            }
            let mut guard = self.lock();
            guard.spot_calls.push(request);
            guard
                .readings
                .pop_front()
                .or(guard.default_reading)
                .ok_or_else(|| {
                    CalibrationError::InvalidOutput("no scripted spot reading remaining".into())
                })
        })
    }

    fn run_colprof(
        &self,
        request: ColprofRequest,
        cancel: CalibrationCancelToken,
    ) -> CalibrationFuture<'_, Result<PathBuf, CalibrationError>> {
        Box::pin(async move {
            if let Some(err) = self.wait_or_cancel(&cancel).await? {
                return Err(err);
            }
            let icm_path = append_icm_extension(&request.out_base);
            self.lock().colprof_calls.push(request);
            Ok(icm_path)
        })
    }

    fn run_collink(
        &self,
        request: CollinkRequest,
        cancel: CalibrationCancelToken,
    ) -> CalibrationFuture<'_, Result<CollinkResult, CalibrationError>> {
        Box::pin(async move {
            if let Some(err) = self.wait_or_cancel(&cancel).await? {
                return Err(err);
            }
            let mut guard = self.lock();
            let lut_size = if guard.collink_lut_size > 0 {
                guard.collink_lut_size
            } else {
                request.lut_size.as_u32() as usize
            };
            let cube_path = request.devlink_output.with_extension("cube");
            let devlink_path = request.devlink_output.clone();
            guard.collink_calls.push(request);
            Ok(CollinkResult {
                devlink_path,
                cube_path,
                lut_size,
            })
        })
    }
}

#[derive(Debug, Default)]
pub struct OfflineCalibrationTransport;

fn offline_unavailable<T: Send + 'static>()
-> CalibrationFuture<'static, Result<T, CalibrationError>> {
    Box::pin(async {
        Err(CalibrationError::ToolUnavailable(
            "offline calibration transport".to_owned(),
        ))
    })
}

impl CalibrationTransport for OfflineCalibrationTransport {
    fn probe_tools(&self) -> CalibrationFuture<'_, Result<ArgyllToolStatus, CalibrationError>> {
        Box::pin(async { Ok(ArgyllToolStatus::default()) })
    }

    fn probe_sensor(&self) -> CalibrationFuture<'_, Result<SensorProbeResult, CalibrationError>> {
        offline_unavailable()
    }

    fn list_ccss(&self) -> CalibrationFuture<'_, Result<Vec<CcssEntry>, CalibrationError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn measure_spot(
        &self,
        _request: SpotMeasureRequest,
        _cancel: CalibrationCancelToken,
    ) -> CalibrationFuture<'_, Result<SpotReading, CalibrationError>> {
        offline_unavailable()
    }

    fn run_colprof(
        &self,
        _request: ColprofRequest,
        _cancel: CalibrationCancelToken,
    ) -> CalibrationFuture<'_, Result<PathBuf, CalibrationError>> {
        offline_unavailable()
    }

    fn run_collink(
        &self,
        _request: CollinkRequest,
        _cancel: CalibrationCancelToken,
    ) -> CalibrationFuture<'_, Result<CollinkResult, CalibrationError>> {
        offline_unavailable()
    }
}
