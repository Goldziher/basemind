use super::*;

#[test]
fn every_mode_survives_the_state_code_round_trip() {
    for (mode, code) in [
        (PythonResolver::Stackgraph, 0),
        (PythonResolver::Hybrid, 1),
        (PythonResolver::Ty, 2),
        (PythonResolver::Ruff, 3),
    ] {
        assert_eq!(encode(mode), code);
        assert_eq!(decode(code), mode);
    }
}

#[test]
fn an_unknown_state_code_reads_as_the_default_mode() {
    assert_eq!(decode(200), PythonResolver::Stackgraph);
}

#[test]
fn only_python_blobs_carry_the_mode() {
    assert_eq!(stamp_for("python", PythonResolver::Hybrid), PythonResolver::Hybrid);
    assert_eq!(stamp_for("java", PythonResolver::Hybrid), PythonResolver::Stackgraph);
    assert_eq!(stamp_for("typescript", PythonResolver::Ty), PythonResolver::Stackgraph);
}

#[cfg(feature = "code-intel-python")]
#[test]
fn a_python_build_keeps_ruff() {
    assert_eq!(effective(PythonResolver::Ruff), PythonResolver::Ruff);
}

#[cfg(not(feature = "code-intel-python"))]
#[test]
fn a_build_without_python_resolves_ruff_as_stackgraph() {
    assert_eq!(effective(PythonResolver::Ruff), PythonResolver::Stackgraph);
}

#[cfg(feature = "code-intel-ty")]
#[test]
fn a_ty_build_keeps_the_requested_mode() {
    assert_eq!(effective(PythonResolver::Hybrid), PythonResolver::Hybrid);
    assert_eq!(effective(PythonResolver::Ty), PythonResolver::Ty);
}

#[cfg(not(feature = "code-intel-ty"))]
#[test]
fn a_build_without_ty_resolves_every_mode_as_stackgraph() {
    assert_eq!(effective(PythonResolver::Hybrid), PythonResolver::Stackgraph);
    assert_eq!(effective(PythonResolver::Ty), PythonResolver::Stackgraph);
}
