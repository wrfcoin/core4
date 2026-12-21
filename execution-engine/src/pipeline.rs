use crate::docker::ContainerRuntime;
use crate::error::ExecutionError;
use crate::models::WeatherModel;
use crate::types::{ModelRunResult, ModelRunSpec};
use std::sync::Arc;
use std::time::Instant;

/// Orchestrates the full execution pipeline: prepare inputs -> run Docker steps -> extract outputs.
pub struct ExecutionPipeline<R: ContainerRuntime + ?Sized> {
    runtime: Arc<R>,
}

impl<R: ContainerRuntime + ?Sized> ExecutionPipeline<R> {
    pub fn new(runtime: Arc<R>) -> Self {
        Self { runtime }
    }

    /// Execute a model run end-to-end.
    ///
    /// Iterates over each `ContainerStep` returned by `prepare_inputs`,
    /// running them sequentially with shared bind mounts. Fails fast on
    /// non-zero exit from any step.
    pub async fn execute(
        &self,
        model: &dyn WeatherModel,
        spec: &ModelRunSpec,
    ) -> Result<ModelRunResult, ExecutionError> {
        spec.validate()?;
        let start = Instant::now();

        // Create a temporary working directory
        let work_dir = tempfile::tempdir()?;
        let work_path = work_dir.path().to_string_lossy().to_string();

        // Ensure Docker image is available
        self.runtime.ensure_image(model.docker_image()).await?;

        // Prepare model inputs (multi-step)
        let prepared = model.prepare_inputs(spec, &work_path).await?;

        let limits = if spec.resource_limits.timeout_secs > 0 {
            spec.resource_limits.clone()
        } else {
            model.default_resource_limits()
        };

        // Execute each step sequentially, fail fast on non-zero exit
        let mut all_logs = String::new();
        let mut last_exit_code: i64 = 0;
        for step in &prepared.steps {
            let (exit_code, logs) = self
                .runtime
                .run_container(
                    model.docker_image(),
                    step.cmd.clone(),
                    prepared.env.clone(),
                    &work_path,
                    prepared.binds.clone(),
                    &limits,
                )
                .await?;

            all_logs.push_str(&format!("--- {} ---\n{}\n", step.name, logs));
            last_exit_code = exit_code;

            if exit_code != 0 {
                let execution_time = start.elapsed().as_secs_f64();
                return Ok(ModelRunResult {
                    run_id: spec.run_id.clone(),
                    success: false,
                    exit_code,
                    execution_time_secs: execution_time,
                    output: None,
                    error: Some(format!(
                        "step '{}' exited with code {exit_code}",
                        step.name
                    )),
                });
            }
        }

        let execution_time = start.elapsed().as_secs_f64();

        // Extract outputs
        match model.extract_outputs(&work_path, &all_logs).await {
            Ok(output) => Ok(ModelRunResult {
                run_id: spec.run_id.clone(),
                success: true,
                exit_code: last_exit_code,
                execution_time_secs: execution_time,
                output: Some(output),
                error: None,
            }),
            Err(e) => Ok(ModelRunResult {
                run_id: spec.run_id.clone(),
                success: false,
                exit_code: last_exit_code,
                execution_time_secs: execution_time,
                output: None,
                error: Some(e.to_string()),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docker::MockContainerRuntime;
    use crate::types::{ContainerStep, ModelOutput, PreparedInputs, ResourceLimits};
    use std::sync::Arc;

    // A simple test model for the pipeline
    struct TestModel;

    #[async_trait::async_trait]
    impl WeatherModel for TestModel {
        fn model_id(&self) -> &str { "test-model" }
        fn docker_image(&self) -> &str { "test:latest" }
        fn default_resource_limits(&self) -> ResourceLimits { ResourceLimits::default() }

        async fn prepare_inputs(
            &self,
            _spec: &ModelRunSpec,
            _work_dir: &str,
        ) -> Result<PreparedInputs, ExecutionError> {
            Ok(PreparedInputs {
                steps: vec![ContainerStep {
                    name: "echo".to_string(),
                    cmd: vec!["echo".to_string(), "hello".to_string()],
                }],
                binds: vec![],
                env: vec![],
            })
        }

        async fn extract_outputs(
            &self,
            _work_dir: &str,
            _logs: &str,
        ) -> Result<ModelOutput, ExecutionError> {
            Ok(ModelOutput {
                output_hash: "abc123".to_string(),
                variables: vec!["temp".to_string()],
                output_size_bytes: 100,
                output_paths: vec![],
            })
        }
    }

    /// Two-step test model to verify multi-step execution
    struct TwoStepModel;

    #[async_trait::async_trait]
    impl WeatherModel for TwoStepModel {
        fn model_id(&self) -> &str { "two-step" }
        fn docker_image(&self) -> &str { "test:latest" }
        fn default_resource_limits(&self) -> ResourceLimits { ResourceLimits::default() }

        async fn prepare_inputs(
            &self,
            _spec: &ModelRunSpec,
            _work_dir: &str,
        ) -> Result<PreparedInputs, ExecutionError> {
            Ok(PreparedInputs {
                steps: vec![
                    ContainerStep {
                        name: "step-1".to_string(),
                        cmd: vec!["echo".to_string(), "step1".to_string()],
                    },
                    ContainerStep {
                        name: "step-2".to_string(),
                        cmd: vec!["echo".to_string(), "step2".to_string()],
                    },
                ],
                binds: vec!["/tmp/test:/data:rw".to_string()],
                env: vec!["FOO=bar".to_string()],
            })
        }

        async fn extract_outputs(
            &self,
            _work_dir: &str,
            _logs: &str,
        ) -> Result<ModelOutput, ExecutionError> {
            Ok(ModelOutput {
                output_hash: "def456".to_string(),
                variables: vec!["temp".to_string()],
                output_size_bytes: 200,
                output_paths: vec![],
            })
        }
    }

    #[tokio::test]
    async fn pipeline_success() {
        let mut mock_runtime = MockContainerRuntime::new();

        mock_runtime
            .expect_ensure_image()
            .returning(|_| Ok(()));

        mock_runtime
            .expect_run_container()
            .returning(|_, _, _, _, _, _| Ok((0, "success".to_string())));

        let pipeline = ExecutionPipeline::new(Arc::new(mock_runtime));
        let spec = ModelRunSpec {
            run_id: "run-1".to_string(),
            model_id: "test-model".to_string(),
            region: "us-east".to_string(),
            horizon_hours: 24,
            resource_limits: ResourceLimits::default(),
            params: serde_json::json!({}),
        };

        let result = pipeline.execute(&TestModel, &spec).await.unwrap();
        assert!(result.success);
        assert_eq!(result.exit_code, 0);
        assert!(result.output.is_some());
    }

    #[tokio::test]
    async fn pipeline_multi_step_success() {
        let mut mock_runtime = MockContainerRuntime::new();

        mock_runtime
            .expect_ensure_image()
            .returning(|_| Ok(()));

        mock_runtime
            .expect_run_container()
            .times(2)
            .returning(|_, _, _, _, _, _| Ok((0, "ok".to_string())));

        let pipeline = ExecutionPipeline::new(Arc::new(mock_runtime));
        let spec = ModelRunSpec {
            run_id: "run-multi".to_string(),
            model_id: "two-step".to_string(),
            region: "us-east".to_string(),
            horizon_hours: 24,
            resource_limits: ResourceLimits::default(),
            params: serde_json::json!({}),
        };

        let result = pipeline.execute(&TwoStepModel, &spec).await.unwrap();
        assert!(result.success);
    }

    #[tokio::test]
    async fn pipeline_multi_step_fails_fast() {
        let mut mock_runtime = MockContainerRuntime::new();

        mock_runtime
            .expect_ensure_image()
            .returning(|_| Ok(()));

        // First step fails — second step should NOT be called
        mock_runtime
            .expect_run_container()
            .times(1)
            .returning(|_, _, _, _, _, _| Ok((1, "step1 failed".to_string())));

        let pipeline = ExecutionPipeline::new(Arc::new(mock_runtime));
        let spec = ModelRunSpec {
            run_id: "run-fail".to_string(),
            model_id: "two-step".to_string(),
            region: "us-east".to_string(),
            horizon_hours: 24,
            resource_limits: ResourceLimits::default(),
            params: serde_json::json!({}),
        };

        let result = pipeline.execute(&TwoStepModel, &spec).await.unwrap();
        assert!(!result.success);
        assert!(result.error.unwrap().contains("step-1"));
    }

    #[tokio::test]
    async fn pipeline_nonzero_exit() {
        let mut mock_runtime = MockContainerRuntime::new();

        mock_runtime
            .expect_ensure_image()
            .returning(|_| Ok(()));

        mock_runtime
            .expect_run_container()
            .returning(|_, _, _, _, _, _| Ok((1, "error output".to_string())));

        let pipeline = ExecutionPipeline::new(Arc::new(mock_runtime));
        let spec = ModelRunSpec {
            run_id: "run-2".to_string(),
            model_id: "test-model".to_string(),
            region: "us-east".to_string(),
            horizon_hours: 24,
            resource_limits: ResourceLimits::default(),
            params: serde_json::json!({}),
        };

        let result = pipeline.execute(&TestModel, &spec).await.unwrap();
        assert!(!result.success);
        assert_eq!(result.exit_code, 1);
        assert!(result.error.is_some());
    }

    #[tokio::test]
    async fn pipeline_image_pull_failure() {
        let mut mock_runtime = MockContainerRuntime::new();

        mock_runtime
            .expect_ensure_image()
            .returning(|_| Err(ExecutionError::Docker("pull failed".to_string())));

        let pipeline = ExecutionPipeline::new(Arc::new(mock_runtime));
        let spec = ModelRunSpec {
            run_id: "run-3".to_string(),
            model_id: "test-model".to_string(),
            region: "us-east".to_string(),
            horizon_hours: 24,
            resource_limits: ResourceLimits::default(),
            params: serde_json::json!({}),
        };

        let result = pipeline.execute(&TestModel, &spec).await;
        assert!(result.is_err());
    }

    struct FailingExtractModel;

    #[async_trait::async_trait]
    impl WeatherModel for FailingExtractModel {
        fn model_id(&self) -> &str { "fail-extract" }
        fn docker_image(&self) -> &str { "test:latest" }
        fn default_resource_limits(&self) -> ResourceLimits { ResourceLimits::default() }

        async fn prepare_inputs(
            &self,
            _spec: &ModelRunSpec,
            _work_dir: &str,
        ) -> Result<PreparedInputs, ExecutionError> {
            Ok(PreparedInputs {
                steps: vec![ContainerStep {
                    name: "ok-step".to_string(),
                    cmd: vec!["echo".to_string(), "ok".to_string()],
                }],
                binds: vec![],
                env: vec![],
            })
        }

        async fn extract_outputs(
            &self,
            _work_dir: &str,
            _logs: &str,
        ) -> Result<ModelOutput, ExecutionError> {
            Err(ExecutionError::OutputParsing("incomplete output".to_string()))
        }
    }

    #[tokio::test]
    async fn pipeline_failed_extraction_cannot_report_success_or_artifact() {
        let mut mock_runtime = MockContainerRuntime::new();
        mock_runtime.expect_ensure_image().returning(|_| Ok(()));
        mock_runtime
            .expect_run_container()
            .returning(|_, _, _, _, _, _| Ok((0, "ok".to_string())));

        let pipeline = ExecutionPipeline::new(Arc::new(mock_runtime));
        let spec = ModelRunSpec {
            run_id: "run-extract-fail".to_string(),
            model_id: "fail-extract".to_string(),
            region: "us-east".to_string(),
            horizon_hours: 24,
            resource_limits: ResourceLimits::default(),
            params: serde_json::json!({}),
        };

        let result = pipeline.execute(&FailingExtractModel, &spec).await.unwrap();
        assert!(!result.success);
        assert!(result.output.is_none());
        assert!(result.error.unwrap().contains("incomplete output"));
    }

    struct FailPrepareModel {
        captured_work_dir: Arc<std::sync::Mutex<Option<String>>>,
    }

    #[async_trait::async_trait]
    impl WeatherModel for FailPrepareModel {
        fn model_id(&self) -> &str { "fail-prepare" }
        fn docker_image(&self) -> &str { "test:latest" }
        fn default_resource_limits(&self) -> ResourceLimits { ResourceLimits::default() }
        async fn prepare_inputs(
            &self,
            _spec: &ModelRunSpec,
            work_dir: &str,
        ) -> Result<PreparedInputs, ExecutionError> {
            assert!(
                std::path::Path::new(work_dir).exists(),
                "scratch dir should exist during prepare_inputs"
            );
            *self.captured_work_dir.lock().unwrap() = Some(work_dir.to_string());
            Err(ExecutionError::InputDownload("prepare failed".into()))
        }
        async fn extract_outputs(
            &self,
            _work_dir: &str,
            _logs: &str,
        ) -> Result<ModelOutput, ExecutionError> {
            unreachable!("extract_outputs must not run when prepare_inputs fails")
        }
    }

    #[tokio::test]
    async fn early_prepare_failure_runs_no_steps_and_cleans_scratch_dir() {
        let mut mock_runtime = MockContainerRuntime::new();
        mock_runtime.expect_ensure_image().returning(|_| Ok(()));
        mock_runtime.expect_run_container().times(0);

        let captured = Arc::new(std::sync::Mutex::new(None));
        let model = FailPrepareModel {
            captured_work_dir: captured.clone(),
        };
        let pipeline = ExecutionPipeline::new(Arc::new(mock_runtime));
        let spec = ModelRunSpec {
            run_id: "run-prep-fail".to_string(),
            model_id: "fail-prepare".to_string(),
            region: "us-east".to_string(),
            horizon_hours: 24,
            resource_limits: ResourceLimits::default(),
            params: serde_json::json!({}),
        };
        let err = pipeline.execute(&model, &spec).await.unwrap_err();
        assert!(err.to_string().contains("prepare failed"));
        let scratch = captured
            .lock()
            .unwrap()
            .clone()
            .expect("prepare_inputs must have captured scratch work_dir");
        assert!(
            !std::path::Path::new(&scratch).exists(),
            "scratch dir {scratch} must be removed on early prepare failure"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn overlapping_runs_with_same_label_use_distinct_dirs_and_isolate_failure() {
        use std::sync::Mutex;
        use std::time::Duration;
        use tokio::sync::Barrier;

        struct TaggedTwoStepModel {
            tag: &'static str,
            barrier: Arc<Barrier>,
            live_dirs: Arc<Mutex<Vec<(String, String)>>>,
        }

        #[async_trait::async_trait]
        impl WeatherModel for TaggedTwoStepModel {
            fn model_id(&self) -> &str { "two-step" }
            fn docker_image(&self) -> &str { "test:latest" }
            fn default_resource_limits(&self) -> ResourceLimits { ResourceLimits::default() }
            async fn prepare_inputs(
                &self,
                _spec: &ModelRunSpec,
                work_dir: &str,
            ) -> Result<PreparedInputs, ExecutionError> {
                assert!(
                    std::path::Path::new(work_dir).exists(),
                    "scratch dir must exist during prepare_inputs"
                );
                self.live_dirs
                    .lock()
                    .unwrap()
                    .push((self.tag.to_string(), work_dir.to_string()));
                // Wait asynchronously so both runs overlap with distinct live tempdirs.
                self.barrier.wait().await;
                Ok(PreparedInputs {
                    steps: vec![
                        ContainerStep {
                            name: "step-1".to_string(),
                            cmd: vec![self.tag.to_string(), "step1".to_string()],
                        },
                        ContainerStep {
                            name: "step-2".to_string(),
                            cmd: vec![self.tag.to_string(), "step2".to_string()],
                        },
                    ],
                    binds: vec![],
                    env: vec![],
                })
            }
            async fn extract_outputs(
                &self,
                work_dir: &str,
                _logs: &str,
            ) -> Result<ModelOutput, ExecutionError> {
                Ok(ModelOutput {
                    output_hash: format!("ok:{work_dir}"),
                    variables: vec!["temp".to_string()],
                    output_size_bytes: 10,
                    output_paths: vec![],
                })
            }
        }

        let barrier = Arc::new(Barrier::new(2));
        let live_dirs = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let seen_steps = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let seen_clone = seen_steps.clone();

        let mut mock_runtime = MockContainerRuntime::new();
        mock_runtime.expect_ensure_image().returning(|_| Ok(()));
        mock_runtime
            .expect_run_container()
            .times(4)
            .returning(move |_, cmd, _, work_dir, _, _| {
                let tag = cmd[0].clone();
                let step = cmd[1].clone();
                seen_clone.lock().unwrap().push((tag.clone(), work_dir.to_string()));
                if step == "step2" && tag == "fail-run" {
                    Ok((2, "step2 failed".into()))
                } else {
                    Ok((0, format!("{step} ok")))
                }
            });

        let pipeline = Arc::new(ExecutionPipeline::new(Arc::new(mock_runtime)));
        let spec = ModelRunSpec {
            run_id: "shared-label".to_string(),
            model_id: "two-step".to_string(),
            region: "us-east".to_string(),
            horizon_hours: 24,
            resource_limits: ResourceLimits::default(),
            params: serde_json::json!({}),
        };

        let p_ok = pipeline.clone();
        let spec_ok = spec.clone();
        let m_ok = TaggedTwoStepModel {
            tag: "ok-run",
            barrier: barrier.clone(),
            live_dirs: live_dirs.clone(),
        };
        let p_fail = pipeline.clone();
        let spec_fail = spec.clone();
        let m_fail = TaggedTwoStepModel {
            tag: "fail-run",
            barrier: barrier.clone(),
            live_dirs: live_dirs.clone(),
        };

        let ok_task = tokio::spawn(async move { p_ok.execute(&m_ok, &spec_ok).await });
        let fail_task = tokio::spawn(async move { p_fail.execute(&m_fail, &spec_fail).await });

        let (ok_join, fail_join) = tokio::time::timeout(Duration::from_secs(5), async {
            (ok_task.await, fail_task.await)
        })
        .await
        .expect("overlapping pipeline test must not hang");

        let r_ok = ok_join.unwrap().unwrap();
        let r_fail = fail_join.unwrap().unwrap();
        assert!(r_ok.success && r_ok.output.is_some());
        assert!(!r_fail.success && r_fail.output.is_none());

        let recorded = live_dirs.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        let ok_dir = recorded.iter().find(|(t, _)| t == "ok-run").unwrap().1.clone();
        let fail_dir = recorded.iter().find(|(t, _)| t == "fail-run").unwrap().1.clone();
        assert_ne!(ok_dir, fail_dir, "overlapping runs must use distinct workdirs");
        let step_dirs = seen_steps.lock().unwrap();
        assert!(step_dirs.iter().any(|(t, d)| t == "ok-run" && d == &ok_dir));
        assert!(step_dirs.iter().any(|(t, d)| t == "fail-run" && d == &fail_dir));
    }
}
