//! Execution-provider selection.
//!
//! This crate defaults AMD iGPU acceleration to
//! [`ort::ep::MIGraphX`](ort::ep::MIGraphX), *not*
//! [`ort::ep::ROCm`](ort::ep::ROCm), on purpose. `breadpad-shared/src/
//! classifier.rs::try_load_session` used the classic `ROCMExecutionProvider`
//! and, per the hard-won lesson recorded in this machine's own operator
//! notes (`breadsearch-gpu-backends`, from `breadsearch`'s own history),
//! that EP silently no-ops on this class of system and falls back to CPU
//! with zero visible error: distro ROCm ONNX Runtime builds (e.g. Arch's
//! `onnxruntime-rocm`) are commonly compiled with `--use_migraphx`, not
//! `--use_rocm`, so `ROCMExecutionProvider` never actually registers, and
//! nothing surfaces that fact unless a `tracing` subscriber is initialized
//! to catch ONNX Runtime's own EP-registration log line. `breadmill/src/
//! embed.rs::rocm_session` already got this right; this module promotes
//! that provider choice (and the loud logging around it) to the shared
//! crate so it can't silently regress in any consumer again.
//!
//! Provider construction is feature gated (ECO-78): this crate only
//! references an `ort` execution provider type when the matching bread-onnx
//! feature (`migraphx`, `cuda`, `openvino`, or `vitis`) is enabled. A CPU
//! only consumer therefore never depends on ort features it deliberately
//! left disabled. Requesting a non-CPU provider whose feature is not
//! compiled in resolves to a loud CPU fallback, mirroring the fallback
//! `breadmill` applies when a backend was not compiled into its binary.
//! Session building defers that fallback: an uncompiled provider
//! contributes no dispatch at its own position, and a single trailing
//! CPU dispatch stands in for every deferred provider behind all of the
//! compiled dispatches, so a CPU fallback can never sit ahead of a
//! compiled provider the caller listed after it.

use std::path::PathBuf;

/// A requested execution provider, in the shared vocabulary consumers use.
/// Convert to an `ort` dispatch entry with [`Provider::to_dispatch`].
#[derive(Debug, Clone)]
pub enum Provider {
    Cpu,
    /// AMD iGPU/dGPU via MIGraphX (ROCm-backed onnxruntime builds). See this
    /// module's doc comment for why this, not `ROCm`, is the correct
    /// choice on this class of system.
    MiGraphX {
        device_id: i32,
    },
    /// NVIDIA GPU via CUDA.
    Cuda {
        device_id: i32,
    },
    /// Intel iGPU/dGPU (Arc) via OpenVINO. `cache_dir` stores OpenVINO's
    /// compiled-model blobs between runs.
    OpenVino {
        device_type: String,
        cache_dir: PathBuf,
    },
    /// AMD XDNA NPU via the VitisAI execution provider (Ryzen AI SDK).
    /// `cache_dir` stores the compiled NPU model between runs.
    Vitis {
        config_file: PathBuf,
        cache_dir: PathBuf,
        cache_key: String,
    },
}

impl Provider {
    pub fn name(&self) -> &'static str {
        match self {
            Provider::Cpu => "CPU",
            Provider::MiGraphX { .. } => "MIGraphX (AMD iGPU/dGPU)",
            Provider::Cuda { .. } => "CUDA (NVIDIA GPU)",
            Provider::OpenVino { .. } => "OpenVINO (Intel iGPU/dGPU)",
            Provider::Vitis { .. } => "VitisAI (AMD XDNA NPU)",
        }
    }

    /// The literal execution-provider name ONNX Runtime's own log line
    /// reports on successful registration (e.g. `"Successfully registered
    /// \`MIGraphXExecutionProvider\`"`); used to build the loud log hint in
    /// [`crate::session::build_session`].
    fn ort_registration_name(&self) -> &'static str {
        match self {
            Provider::Cpu => "CPUExecutionProvider",
            Provider::MiGraphX { .. } => "MIGraphXExecutionProvider",
            Provider::Cuda { .. } => "CUDAExecutionProvider",
            Provider::OpenVino { .. } => "OpenVINOExecutionProvider",
            Provider::Vitis { .. } => "VitisAIExecutionProvider",
        }
    }

    /// The bread-onnx feature that must be enabled for this provider to
    /// dispatch for real, or `None` when it already can (CPU always can,
    /// every other provider needs its matching feature; see the module
    /// doc).
    pub(crate) fn missing_feature(&self) -> Option<&'static str> {
        match self {
            Provider::Cpu => None,
            Provider::MiGraphX { .. } => (!cfg!(feature = "migraphx")).then_some("migraphx"),
            Provider::Cuda { .. } => (!cfg!(feature = "cuda")).then_some("cuda"),
            Provider::OpenVino { .. } => (!cfg!(feature = "openvino")).then_some("openvino"),
            Provider::Vitis { .. } => (!cfg!(feature = "vitis")).then_some("vitis"),
        }
    }

    /// Whether this provider's ort dispatch can be constructed in the
    /// current build.
    pub(crate) fn compiled_in(&self) -> bool {
        self.missing_feature().is_none()
    }

    /// Whether [`Provider::to_dispatch`] for this provider yields a CPU
    /// dispatch: either CPU was requested, or a non-CPU provider without
    /// its feature compiled in falls back to CPU. Session building
    /// combines this with [`Provider::compiled_in`] to tell an explicit
    /// CPU dispatch apart from a deferred uncompiled fallback.
    pub(crate) fn resolves_to_cpu(&self) -> bool {
        matches!(self, Provider::Cpu) || !self.compiled_in()
    }

    /// Loud CPU fallback for a provider whose bread-onnx feature is not
    /// enabled in this build. `feature` is the feature name the consumer
    /// must enable on bread-onnx (not on ort directly) to get the real
    /// dispatch.
    #[allow(dead_code)] // unreachable only when every provider feature is on
    fn cpu_fallback(
        &self,
        feature: &'static str,
    ) -> anyhow::Result<ort::ep::ExecutionProviderDispatch> {
        self.log_cpu_fallback(feature);
        Ok(ort::ep::CPU::default().build())
    }

    fn log_cpu_fallback(&self, feature: &'static str) {
        tracing::error!(
            "bread-onnx: {} was requested but the {} feature is not compiled into this \
             build; falling back to CPU. Rebuild the consuming binary with the bread-onnx \
             {} feature enabled to use this provider",
            self.name(),
            feature,
            feature
        );
    }

    /// Log the CPU fallback for a provider that session building is
    /// deferring: the provider contributes no dispatch at its own
    /// position, and session building emits a single trailing CPU
    /// dispatch for it instead (see [`crate::session::build_session`]).
    /// No-op for compiled-in providers.
    pub(crate) fn log_deferred_cpu_fallback(&self) {
        if let Some(feature) = self.missing_feature() {
            self.log_cpu_fallback(feature);
        }
    }

    pub(crate) fn to_dispatch(&self) -> anyhow::Result<ort::ep::ExecutionProviderDispatch> {
        Ok(match self {
            Provider::Cpu => ort::ep::CPU::default().build(),
            Provider::MiGraphX { device_id } => {
                #[cfg(feature = "migraphx")]
                {
                    ensure_migraphx_cache_path_default()?;
                    ort::ep::MIGraphX::default()
                        .with_device_id(*device_id)
                        .build()
                }
                #[cfg(not(feature = "migraphx"))]
                {
                    let _ = device_id;
                    self.cpu_fallback("migraphx")?
                }
            }
            Provider::Cuda { device_id } => {
                #[cfg(feature = "cuda")]
                {
                    ort::ep::CUDA::default().with_device_id(*device_id).build()
                }
                #[cfg(not(feature = "cuda"))]
                {
                    let _ = device_id;
                    self.cpu_fallback("cuda")?
                }
            }
            Provider::OpenVino {
                device_type,
                cache_dir,
            } => {
                #[cfg(feature = "openvino")]
                {
                    std::fs::create_dir_all(cache_dir)?;
                    ort::ep::OpenVINO::default()
                        .with_device_type(device_type.clone())
                        .with_cache_dir(cache_dir.to_string_lossy())
                        .build()
                }
                #[cfg(not(feature = "openvino"))]
                {
                    let _ = (device_type, cache_dir);
                    self.cpu_fallback("openvino")?
                }
            }
            Provider::Vitis {
                config_file,
                cache_dir,
                cache_key,
            } => {
                #[cfg(feature = "vitis")]
                {
                    std::fs::create_dir_all(cache_dir)?;
                    ort::ep::Vitis::default()
                        .with_config_file(config_file.to_string_lossy())
                        .with_cache_dir(cache_dir.to_string_lossy())
                        .with_cache_key(cache_key.clone())
                        .build()
                }
                #[cfg(not(feature = "vitis"))]
                {
                    let _ = (config_file, cache_dir, cache_key);
                    self.cpu_fallback("vitis")?
                }
            }
        })
    }

    /// Log a loud, consistent "using X" line plus (for non-CPU providers) a
    /// reminder of exactly what to grep ONNX Runtime's own log output for:
    /// this is the "at minimum log EP registration success/failure loudly
    /// by default" half of the fix, independent of whether the caller has
    /// wired up `tracing_subscriber` (all three current consumers already
    /// do, at their own startup).
    pub(crate) fn log_selection(&self) {
        tracing::info!("bread-onnx: requesting {} execution provider", self.name());
        // A provider that is not compiled in never reaches ONNX Runtime:
        // to_dispatch logs the CPU fallback error for it instead, so the
        // registration grep hint below would only mislead.
        if !matches!(self, Provider::Cpu) && self.compiled_in() {
            tracing::info!(
                "bread-onnx: check ONNX Runtime's own log output for \"Successfully registered \
                 `{}`\": if it's missing, the ONNX Runtime build in use wasn't compiled/shipped \
                 with this provider and inference silently fell back to CPU. This line only \
                 appears if a `tracing` subscriber is initialized.",
                self.ort_registration_name()
            );
        }
    }
}

/// MIGraphX has no Rust-level "cache directory" builder (unlike OpenVINO/
/// Vitis above); it's controlled purely by the `ORT_MIGRAPHX_MODEL_CACHE_PATH`
/// environment variable, read by the underlying MIGraphX library at EP-
/// registration time. Left unset, MIGraphX still *works*, but recompiles
/// every kernel from scratch on every single session build, no persistence
/// between runs, or even between two sessions in the same process. Found via
/// this pass's own migration: `breadmill`'s packaged systemd unit already
/// sets this explicitly (`packaging/breadmill.service`), but nothing
/// enforced any other consumer doing the same, and `breadpad` (which had no
/// systemd unit or cache path at all) hit exactly this: every
/// `Classifier::load` call during its own test suite recompiled from a cold
/// cache, visible as repeated `migraphx_save: Error: ... write_buffer:
/// Failure opening file: ""/<hash>.mxr` log lines (an empty path prefix,
/// i.e. the env var was never set) and multi-minute test runs.
///
/// This sets a sensible shared default (`~/.cache/bread-onnx/migraphx`) if
/// the caller hasn't already set one, so every consumer gets kernel-cache
/// persistence for free instead of only the ones that remembered to
/// configure it themselves.
#[cfg(feature = "migraphx")]
fn ensure_migraphx_cache_path_default() -> anyhow::Result<()> {
    if std::env::var_os("ORT_MIGRAPHX_MODEL_CACHE_PATH").is_some() {
        return Ok(());
    }
    let dir = bread_utils::xdg::cache_dir("bread-onnx").join("migraphx");
    std::fs::create_dir_all(&dir)?;
    tracing::info!(
        "bread-onnx: ORT_MIGRAPHX_MODEL_CACHE_PATH not set; defaulting to {} \
         so MIGraphX kernel compiles persist across runs",
        dir.display()
    );
    // SAFETY: this runs before any session build spawns worker threads that
    // might read the environment concurrently, same caveat as any
    // `set_var` call, documented here rather than papered over.
    unsafe { std::env::set_var("ORT_MIGRAPHX_MODEL_CACHE_PATH", &dir) };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn openvino(cache_dir: PathBuf) -> Provider {
        Provider::OpenVino {
            device_type: "GPU".to_string(),
            cache_dir,
        }
    }

    fn vitis(cache_dir: PathBuf) -> Provider {
        Provider::Vitis {
            config_file: PathBuf::from("vaip_config.json"),
            cache_dir,
            cache_key: "test-cache-key".to_string(),
        }
    }

    #[test]
    fn cpu_dispatch_builds_and_resolves_to_cpu() {
        let cpu = Provider::Cpu;
        assert!(cpu.resolves_to_cpu());
        assert!(cpu.to_dispatch().is_ok());
    }

    /// Every provider whose feature is off must dispatch as CPU (the loud
    /// fallback), must report itself as resolving to CPU so session
    /// building does not append a second CPU dispatch, and must not touch
    /// its cache directory. Compiled-in providers are covered by the
    /// per-feature tests below.
    #[test]
    fn uncompiled_providers_fall_back_to_cpu() {
        #[cfg(not(feature = "migraphx"))]
        {
            let p = Provider::MiGraphX { device_id: 0 };
            assert!(p.resolves_to_cpu());
            assert!(p.to_dispatch().is_ok());
        }
        #[cfg(not(feature = "cuda"))]
        {
            let p = Provider::Cuda { device_id: 0 };
            assert!(p.resolves_to_cpu());
            assert!(p.to_dispatch().is_ok());
        }
        #[cfg(not(feature = "openvino"))]
        {
            let dir = tempfile::tempdir().expect("tempdir");
            let cache_dir = dir.path().join("openvino-cache");
            let p = openvino(cache_dir.clone());
            assert!(p.resolves_to_cpu());
            assert!(p.to_dispatch().is_ok());
            assert!(!cache_dir.exists());
        }
        #[cfg(not(feature = "vitis"))]
        {
            let dir = tempfile::tempdir().expect("tempdir");
            let cache_dir = dir.path().join("vitis-cache");
            let p = vitis(cache_dir.clone());
            assert!(p.resolves_to_cpu());
            assert!(p.to_dispatch().is_ok());
            assert!(!cache_dir.exists());
        }
    }

    #[cfg(feature = "migraphx")]
    #[test]
    fn migraphx_dispatch_builds_when_compiled_in() {
        let p = Provider::MiGraphX { device_id: 0 };
        assert!(!p.resolves_to_cpu());
        assert!(p.to_dispatch().is_ok());
    }

    #[cfg(feature = "cuda")]
    #[test]
    fn cuda_dispatch_builds_when_compiled_in() {
        let p = Provider::Cuda { device_id: 0 };
        assert!(!p.resolves_to_cpu());
        assert!(p.to_dispatch().is_ok());
    }

    #[cfg(feature = "openvino")]
    #[test]
    fn openvino_dispatch_builds_when_compiled_in() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cache_dir = dir.path().join("openvino-cache");
        let p = openvino(cache_dir.clone());
        assert!(!p.resolves_to_cpu());
        assert!(p.to_dispatch().is_ok());
        assert!(cache_dir.is_dir());
    }

    #[cfg(feature = "vitis")]
    #[test]
    fn vitis_dispatch_builds_when_compiled_in() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cache_dir = dir.path().join("vitis-cache");
        let p = vitis(cache_dir.clone());
        assert!(!p.resolves_to_cpu());
        assert!(p.to_dispatch().is_ok());
        assert!(cache_dir.is_dir());
    }
}
