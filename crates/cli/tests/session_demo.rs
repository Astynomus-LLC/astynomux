use std::process::Command;

#[test]
fn session_demo_reports_independent_grids_and_slave_sizes() {
    let result = Command::new(env!("CARGO_BIN_EXE_astynomux-debug"))
        .arg("--session-demo")
        .output()
        .unwrap();
    let output = String::from_utf8(result.stdout).unwrap();
    assert!(
        result.status.success(),
        "{output}\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
    for measurement in [
        "grid 10x5 cursor=(4,1)",
        "grid 11x5 cursor=(5,1)",
        "slave size report: L 10x5",
        "slave size report: R 11x5",
        "L anchored: [\"L02\", \"L03\", \"L04\", \"L05\", \"L06\"]",
        "R anchored: [\"R02\", \"R03\", \"R04\", \"R05\", \"R06\"]",
        "slave size report: L 21x5",
        "without a view: exit 17, final row Some(\"R headless\")",
        "10000 history rows, oldest Some(\"L04\"), newest Some(\"L10003\")",
        "sessions after kill: []",
    ] {
        assert!(
            output.contains(measurement),
            "missing {measurement:?}:\n{output}"
        );
    }
}
