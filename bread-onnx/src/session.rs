//! Session construction with execution-provider fallback.
//!
//! Builds one `ort::session::Session` whose execution-provider dispatch
//! list is the compiled-in entries of `providers` (in caller order) with
//! CPU available behind them: an explicit CPU dispatch stays where the
//! caller put it, a single trailing CPU dispatch stands in for every
//! provider whose feature is not compiled in, and an implicit trailing
//! CPU is appended when no CPU dispatch is present at all. ONNX Runtime
//! tries each listed EP per-node and falls through the list on failure,
//! so this mirrors (and replaces) the identical
//! `.with_execution_providers([primary, CPU])` pattern already proven out
//! in `breadmill/src/embed.rs::rocm_session`
//! /`cuda_session`/`openvino_session`/`npu_session`. Deferring the
//! uncompiled fallback matters: pushing a CPU dispatch at an uncompiled
//! provider's own position would put CPU ahead of a compiled provider
//! listed after it and defeat that provider entirely.

use std::path::Path;

use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;

use crate::provider::Provider;

/// Build the dispatch list for `providers`: compiled-in providers keep
/// caller order, uncompiled providers contribute nothing at their own
/// position (their loud fallback log still fires), and exactly one CPU
/// dispatch trails the list whenever no compiled provider already
/// resolves to CPU. That single trailing entry covers both the deferred
/// uncompiled fallbacks and the implicit CPU guarantee, and it can never
/// sit ahead of a compiled provider listed after an uncompiled one.
fn build_dispatch(
    providers: &[Provider],
) -> anyhow::Result<Vec<ort::ep::ExecutionProviderDispatch>> {
    let mut dispatch = Vec::with_capacity(providers.len() + 1);
    for p in providers {
        p.log_selection();
        if p.compiled_in() {
            dispatch.push(p.to_dispatch()?);
        } else {
            p.log_deferred_cpu_fallback();
        }
    }
    let has_cpu_dispatch = providers
        .iter()
        .any(|p| p.compiled_in() && p.resolves_to_cpu());
    if !has_cpu_dispatch {
        dispatch.push(Provider::Cpu.to_dispatch()?);
    }
    Ok(dispatch)
}

/// Build a session, trying each of `providers` in order (ONNX Runtime falls
/// through per-node on registration failure) with CPU available behind the
/// compiled providers: see [`build_dispatch`] for how uncompiled providers
/// and the trailing CPU entry are ordered. Always logs which provider
/// was requested (see [`Provider::log_selection`]) regardless of whether
/// `tracing_subscriber` is initialized, so at minimum the *attempt* is
/// visible even without wired-up logging; the actual per-EP success/failure
/// detail only surfaces once a subscriber is listening.
pub fn build_session(
    model_path: &Path,
    opt_level: GraphOptimizationLevel,
    providers: &[Provider],
) -> anyhow::Result<Session> {
    let dispatch = build_dispatch(providers)?;

    let mut builder = Session::builder()
        .map_err(|e| anyhow::anyhow!("failed to create ort session builder: {e}"))?
        .with_optimization_level(opt_level)
        .map_err(|e| anyhow::anyhow!("failed to set optimization level: {e}"))?
        .with_execution_providers(dispatch)
        .map_err(|e| anyhow::anyhow!("failed to configure execution providers: {e}"))?;

    builder
        .commit_from_file(model_path)
        .map_err(|e| anyhow::anyhow!("failed to load model from {}: {e}", model_path.display()))
}

#[cfg(test)]
mod tests {

    /// ECO-78 rework: with an uncompiled provider listed ahead of a
    /// compiled one, the deferred CPU fallback must trail behind the
    /// compiled dispatch as a single entry. Pushing the fallback at the
    /// uncompiled provider's own position would yield [CPU, CUDA] and
    /// defeat the compiled provider the caller asked for. This scenario
    /// needs CUDA compiled in and MIGraphX compiled out, which is exactly
    /// the single-feature cuda build.
    #[cfg(all(feature = "cuda", not(feature = "migraphx")))]
    #[test]
    fn uncompiled_fallback_defers_behind_compiled_dispatch() {
        use super::{build_dispatch, Provider};

        let providers = [
            Provider::MiGraphX { device_id: 0 },
            Provider::Cuda { device_id: 0 },
        ];
        let dispatch = build_dispatch(&providers).expect("dispatch builds");
        assert_eq!(dispatch.len(), 2, "one compiled entry, one trailing CPU");

        let rendered = format!("{dispatch:?}");
        let cuda_at = rendered
            .find("CUDAExecutionProvider")
            .expect("compiled CUDA dispatch present");
        let cpu_at = rendered
            .find("CPUExecutionProvider")
            .expect("trailing CPU dispatch present");
        assert!(
            cuda_at < cpu_at,
            "compiled provider must precede the fallback CPU: {rendered}"
        );
        assert_eq!(
            rendered.matches("CPUExecutionProvider").count(),
            1,
            "exactly one CPU dispatch: {rendered}"
        );
        assert!(
            !rendered.contains("MIGraphXExecutionProvider"),
            "uncompiled provider contributes no dispatch: {rendered}"
        );
    }
}
