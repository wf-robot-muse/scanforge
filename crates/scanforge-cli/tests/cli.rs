//! CLI integration tests: run the real `scanforge` binary and check exit
//! codes, help/examples, switch aliases, batch partial failure, and
//! output placement, destination packages, and inspect — the contract
//! scripts and users rely on.

use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "scanforge-cli-test-{}-{}-{}",
        std::process::id(),
        name,
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn scanforge(args: &[&str], cwd: &PathBuf) -> Output {
    Command::new(env!("CARGO_BIN_EXE_scanforge"))
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap()
}

const MESH: &str = "\
ply
format ascii 1.0
element vertex 4
property float x
property float y
property float z
element face 4
property list uchar int vertex_indices
end_header
0 0 0
1 0 0
0 1 0
0 0 1
3 0 2 1
3 0 1 3
3 1 2 3
3 2 0 3
";

const POINTS: &str = "\
ply
format ascii 1.0
element vertex 3
property float x
property float y
property float z
end_header
0 0 0
1 1 1
2 2 2
";

#[test]
fn help_has_examples_and_version_works() {
    let dir = temp_dir("help");
    let out = scanforge(&["--help"], &dir);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("Examples:"));
    assert!(text.contains("scanforge scan.ply -u m"));
    assert!(text.contains("--reduce"));
    assert!(text.contains("Resume / restart:"));
    assert!(text.contains("-?"));

    let out = scanforge(&["-V"], &dir);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("scanforge "));
}

#[test]
fn missing_units_refuses_with_exit_3() {
    let dir = temp_dir("units");
    std::fs::write(dir.join("mesh.ply"), MESH).unwrap();
    let out = scanforge(&["mesh.ply"], &dir);
    assert_eq!(out.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Units not declared"));
    assert!(
        !dir.join("mesh_scanforge/mesh.dxf").exists(),
        "no output without units"
    );
}

#[test]
fn convert_with_aliases_and_output_forms() {
    let dir = temp_dir("convert");
    std::fs::write(dir.join("mesh.ply"), MESH).unwrap();
    std::fs::write(dir.join("cloud.ply"), POINTS).unwrap();

    // Short forms.
    let out = scanforge(&["mesh.ply", "-u", "m"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(dir.join("mesh_scanforge/mesh.dxf").exists());
    // Default (neither --to nor -f) is the AutoCAD package: DXF + E57.
    assert!(dir.join("mesh_scanforge/mesh.e57").exists());
    assert!(dir.join("mesh_scanforge/scanforge-report.txt").exists());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("AutoCAD package (DXF + E57)"), "{stdout}");
    assert!(stdout.contains("Files: mesh.dxf, mesh.e57"), "{stdout}");

    // Long forms with =value, explicit output file, scaled units.
    let out = scanforge(
        &[
            "cloud.ply",
            "--units=m:ft",
            "--output=converted",
            "--mode=point",
        ],
        &dir,
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let dxf = std::fs::read_to_string(dir.join("converted/cloud_scanforge/cloud.dxf")).unwrap();
    assert!(dxf.contains("POINT"));
    assert!(dxf.contains("$INSUNITS"));
}

#[test]
fn batch_partial_failure_continues_and_summarizes() {
    let dir = temp_dir("batch");
    std::fs::write(dir.join("good.ply"), MESH).unwrap();
    std::fs::write(dir.join("bad.ply"), "this is not ply").unwrap();
    std::fs::write(dir.join("also-good.ply"), POINTS).unwrap();

    let out = scanforge(
        &[
            "good.ply",
            "bad.ply",
            "also-good.ply",
            "-u",
            "m",
            "-o",
            "converted/",
        ],
        &dir,
    );
    // First (only) failure is invalid PLY = exit 6.
    assert_eq!(out.status.code(), Some(6));
    assert!(dir.join("converted/good_scanforge/good.dxf").exists());
    assert!(dir
        .join("converted/also-good_scanforge/also-good.dxf")
        .exists());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("2 converted, 1 failed, 3 total"));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("not a PLY file"));
}

#[test]
fn wildcard_expansion_and_unknown_switch() {
    let dir = temp_dir("wildcard");
    std::fs::write(dir.join("a.ply"), MESH).unwrap();
    std::fs::write(dir.join("b.ply"), POINTS).unwrap();
    let out = scanforge(&["*.ply", "-u", "m", "-q"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(dir.join("a_scanforge/a.dxf").exists() && dir.join("b_scanforge/b.dxf").exists());
    // Quiet: no summaries on stdout.
    assert!(out.stdout.is_empty());

    let out = scanforge(&["a.ply", "-u", "m", "--bogus"], &dir);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Unknown switch"));
}

#[test]
fn invalid_option_values_are_descriptive() {
    let dir = temp_dir("invalid");
    std::fs::write(dir.join("mesh.ply"), MESH).unwrap();

    let out = scanforge(&["mesh.ply", "-u", "furlongs"], &dir);
    assert_eq!(out.status.code(), Some(4));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Unknown unit"));

    let out = scanforge(&["mesh.ply", "-u", "m", "-r", "banana"], &dir);
    assert_eq!(out.status.code(), Some(4));

    let out = scanforge(&["mesh.ply", "-u", "m", "-f", "banana"], &dir);
    assert_eq!(out.status.code(), Some(4));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("dxf, obj, glb, e57, las"), "{stderr}");

    let out = scanforge(&["mesh.ply", "-u", "m", "--to", "blender"], &dir);
    assert_eq!(out.status.code(), Some(4));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("autocad"), "{stderr}");
    assert!(stderr.contains("recap"), "{stderr}");
    assert!(stderr.contains("3dsmax"), "{stderr}");

    let out = scanforge(&["missing.ply", "-u", "m"], &dir);
    assert_eq!(out.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&out.stderr).contains("does not exist"));
}

#[test]
fn views_subcommand_writes_six_views_plus_section() {
    let dir = temp_dir("views");
    std::fs::write(dir.join("tetra.ply"), MESH).unwrap();
    let out = scanforge(
        &[
            "views",
            "tetra.ply",
            "-u",
            "m",
            "--section",
            "0.4",
            "--size",
            "256",
            "-o",
            "views-out",
        ],
        &dir,
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Overall dimensions:"), "{stdout}");
    assert!(stdout.contains("Wrote 14 files"), "{stdout}");
    for view in ["front", "back", "left", "right", "top", "bottom", "section"] {
        for ext in ["png", "dxf"] {
            let path = dir.join(format!("views-out/tetra_views/tetra_{view}.{ext}"));
            assert!(path.exists(), "missing {}", path.display());
        }
    }
    let png = std::fs::read(dir.join("views-out/tetra_views/tetra_front.png")).unwrap();
    assert_eq!(&png[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
}

#[test]
fn views_units_gate_and_subsets() {
    let dir = temp_dir("views-gate");
    std::fs::write(dir.join("tetra.ply"), MESH).unwrap();
    // No units: exit 3, same as conversion.
    let out = scanforge(&["views", "tetra.ply"], &dir);
    assert_eq!(out.status.code(), Some(3));
    // Subset + format subset + no dimensions, beside the input.
    let out = scanforge(
        &[
            "views",
            "tetra.ply",
            "--units=m:ft",
            "--views",
            "top,front",
            "-f",
            "dxf",
            "--no-dimensions",
            "-q",
        ],
        &dir,
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(dir.join("tetra_views/tetra_front.dxf").exists());
    assert!(dir.join("tetra_views/tetra_top.dxf").exists());
    assert!(!dir.join("tetra_views/tetra_front.png").exists());
    assert!(!dir.join("tetra_views/tetra_back.dxf").exists());
    let dxf = std::fs::read_to_string(dir.join("tetra_views/tetra_front.dxf")).unwrap();
    assert!(dxf.contains("$INSUNITS\n 70\n2\n"), "feet after m:ft");
    // Unknown view name: invalid option exit 4.
    let out = scanforge(
        &["views", "tetra.ply", "-u", "m", "--views", "sideways"],
        &dir,
    );
    assert_eq!(out.status.code(), Some(4));
}

#[test]
fn help_contains_views_examples() {
    let dir = temp_dir("help-views");
    let out = scanforge(&["--help"], &dir);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("scanforge views house.ply -u m"),
        "{stdout}"
    );
    assert!(stdout.contains("--section 4"));
    assert!(stdout.contains("--views top,front"));
    let out = scanforge(&["views", "--help"], &dir);
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("Views:"));
}

#[test]
fn question_mark_help_and_formatted_errors() {
    let dir = temp_dir("qmark");
    std::fs::write(dir.join("mesh.ply"), MESH).unwrap();

    // -? is help at top level, convert, and views.
    for args in [&["-?"][..], &["mesh.ply", "-?"][..], &["views", "-?"][..]] {
        let out = scanforge(args, &dir);
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("USAGE:"), "{args:?}: {stdout}");
        assert!(stdout.contains("All switches:"), "{args:?}");
        assert!(stdout.contains("Version / license:"), "{args:?}");
    }

    // Unknown switch: did-you-mean + usage + example + help pointer, exit 2.
    let out = scanforge(&["mesh.ply", "--unit", "m"], &dir);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Did you mean --units?"), "{stderr}");
    assert!(stderr.contains("Usage:"), "{stderr}");
    assert!(stderr.contains("Example:"), "{stderr}");
    assert!(stderr.contains("scanforge -?"), "{stderr}");

    // Missing value: exit 2, formatted.
    let out = scanforge(&["mesh.ply", "--units"], &dir);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("needs a value"), "{stderr}");
    assert!(stderr.contains("Usage:"), "{stderr}");

    // Missing units: exit 3, formatted with example.
    let out = scanforge(&["mesh.ply"], &dir);
    assert_eq!(out.status.code(), Some(3));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Units not declared"), "{stderr}");
    assert!(stderr.contains("Example:"), "{stderr}");

    // Invalid value lists valid values: exit 4.
    let out = scanforge(&["mesh.ply", "-u", "furlongs"], &dir);
    assert_eq!(out.status.code(), Some(4));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("mm"), "{stderr}");
    assert!(stderr.contains("Usage:"), "{stderr}");

    // No input: exit 2. Nonexistent input: exit 5.
    let out = scanforge(&["-u", "m"], &dir);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("No input files"));
    let out = scanforge(&["nope.ply", "-u", "m"], &dir);
    assert_eq!(out.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&out.stderr).contains("does not exist"));

    // Views unknown switch suggests views switches.
    let out = scanforge(&["views", "mesh.ply", "--sectoin", "4"], &dir);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Did you mean --section?"));
}

/// Mesh PLY with a header comment (e.g. a units declaration).
fn mesh_with_comment(comment: &str) -> String {
    MESH.replacen(
        "format ascii 1.0\n",
        &format!("format ascii 1.0\ncomment {comment}\n"),
        1,
    )
}

#[test]
fn declared_units_convert_without_u_and_notify() {
    let dir = temp_dir("declared");
    std::fs::write(dir.join("house.ply"), mesh_with_comment("units: meters")).unwrap();
    let out = scanforge(&["house.ply"], &dir);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("Units: meters (declared in file) — output unchanged."),
        "{stdout}"
    );
    let dxf = std::fs::read_to_string(dir.join("house_scanforge/house.dxf")).unwrap();
    // Label-only meters: INSUNITS 6, coordinates unchanged.
    assert!(dxf.contains("$INSUNITS\n 70\n6\n"), "{dxf}");
}

#[test]
fn explicit_units_override_declared() {
    let dir = temp_dir("declared-override");
    std::fs::write(dir.join("house.ply"), mesh_with_comment("units: meters")).unwrap();
    let out = scanforge(&["house.ply", "-u", "m:ft"], &dir);
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("declared in file"), "{stdout}");
    let dxf = std::fs::read_to_string(dir.join("house_scanforge/house.dxf")).unwrap();
    assert!(dxf.contains("$INSUNITS\n 70\n2\n"), "feet after override");
}

#[test]
fn declared_units_batch_is_per_file() {
    let dir = temp_dir("declared-batch");
    std::fs::write(dir.join("a.ply"), mesh_with_comment("units: meters")).unwrap();
    std::fs::write(dir.join("b.ply"), mesh_with_comment("unit: ft")).unwrap();
    std::fs::write(dir.join("c.ply"), MESH).unwrap(); // declares nothing
    let out = scanforge(&["a.ply", "b.ply", "c.ply", "-o", "converted/"], &dir);
    // The undeclared file fails with the missing-units exit code;
    // the declared ones still convert, each with its own unit.
    assert_eq!(out.status.code(), Some(3));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("Units: meters (declared in file) — output unchanged."),
        "{stdout}"
    );
    assert!(
        stdout.contains("Units: feet (declared in file) — output unchanged."),
        "{stdout}"
    );
    assert!(
        stdout.contains("2 converted, 1 failed, 3 total"),
        "{stdout}"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Units not declared"), "{stderr}");
    assert!(stderr.contains("Example:"), "{stderr}");
    let a = std::fs::read_to_string(dir.join("converted/a_scanforge/a.dxf")).unwrap();
    let b = std::fs::read_to_string(dir.join("converted/b_scanforge/b.dxf")).unwrap();
    assert!(a.contains("$INSUNITS\n 70\n6\n"), "a labelled meters");
    assert!(b.contains("$INSUNITS\n 70\n2\n"), "b labelled feet");
    assert!(!dir.join("converted/c_scanforge/c.dxf").exists());
}

#[test]
fn conflicting_declared_units_still_refuse() {
    let dir = temp_dir("declared-conflict");
    let ply = mesh_with_comment("units: m").replacen(
        "comment units: m\n",
        "comment units: m\ncomment units: ft\n",
        1,
    );
    std::fs::write(dir.join("house.ply"), ply).unwrap();
    let out = scanforge(&["house.ply"], &dir);
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Units not declared"));
    assert!(!dir.join("house_scanforge/house.dxf").exists());
}

#[test]
fn declared_units_views_without_u() {
    let dir = temp_dir("declared-views");
    std::fs::write(dir.join("a.ply"), mesh_with_comment("units: meters")).unwrap();
    std::fs::write(dir.join("b.ply"), mesh_with_comment("units = ft")).unwrap();
    std::fs::write(dir.join("c.ply"), MESH).unwrap();
    let out = scanforge(
        &[
            "views",
            "a.ply",
            "b.ply",
            "c.ply",
            "--views",
            "front",
            "-f",
            "dxf",
            "--size",
            "128",
            "-o",
            "views-out",
        ],
        &dir,
    );
    assert_eq!(out.status.code(), Some(3), "undeclared c.ply refuses");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("Units: meters (declared in file) — output unchanged."),
        "{stdout}"
    );
    assert!(
        stdout.contains("Units: feet (declared in file) — output unchanged."),
        "{stdout}"
    );
    assert!(stdout.contains("2 done, 1 failed, 3 total"), "{stdout}");
    let a = std::fs::read_to_string(dir.join("views-out/a_views/a_front.dxf")).unwrap();
    let b = std::fs::read_to_string(dir.join("views-out/b_views/b_front.dxf")).unwrap();
    assert!(a.contains("$INSUNITS\n 70\n6\n"), "a views in meters");
    assert!(b.contains("$INSUNITS\n 70\n2\n"), "b views in feet");
    assert!(!dir.join("views-out/c_views/c_front.dxf").exists());

    // Explicit -u overrides the declaration in views too, no notice.
    let out = scanforge(
        &[
            "views", "a.ply", "-u", "m:ft", "--views", "front", "-f", "dxf", "-o", "views-ft",
        ],
        &dir,
    );
    assert_eq!(out.status.code(), Some(0));
    assert!(!String::from_utf8_lossy(&out.stdout).contains("declared in file"));
    let a = std::fs::read_to_string(dir.join("views-ft/a_views/a_front.dxf")).unwrap();
    assert!(a.contains("$INSUNITS\n 70\n2\n"), "override scales to feet");
}

#[test]
fn house_test_file_views_measure_exactly_via_cli() {
    // CI smoke over the shipped known-size file: exact dimensions
    // (markers flush) and declared-units conversion without -u.
    let dir = temp_dir("house-smoke");
    let house = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/test-files/test-house-mesh-meters.ply");
    let house = house.to_str().unwrap().to_string();
    let out = scanforge(
        &[
            "views",
            &house,
            "-u",
            "m:ft",
            "--views",
            "front",
            "--section",
            "4",
            "--size",
            "256",
            "-o",
            "views-out",
        ],
        &dir,
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("39.37 ft wide x 26.25 ft deep x 19.03 ft high"),
        "{stdout}"
    );
    // Without -u the declared meters are used, output unchanged.
    let out = scanforge(&[&house, "-o", "."], &dir);
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("Units: meters (declared in file) — output unchanged."),
        "{stdout}"
    );
    let dxf = std::fs::read_to_string(
        dir.join("test-house-mesh-meters_scanforge/test-house-mesh-meters.dxf"),
    )
    .unwrap();
    assert!(dxf.contains("$INSUNITS\n 70\n6\n"));
}

const OBJ_MESH: &str = "\
# units: meters
v 0 0 0
v 1 0 0
v 0 1 0
v 0 0 1
f 1 3 2
f 1 2 4
f 2 3 4
f 3 1 4
";

#[test]
fn destination_packages_write_their_files() {
    let dir = temp_dir("destinations");
    std::fs::write(dir.join("mesh.ply"), MESH).unwrap();

    // AutoCAD package via explicit convert subcommand.
    let out = scanforge(
        &[
            "convert", "mesh.ply", "--to", "autocad", "-u", "m", "-o", "cad",
        ],
        &dir,
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for name in ["mesh.dxf", "mesh.e57", "scanforge-report.txt"] {
        assert!(
            dir.join(format!("cad/mesh_scanforge/{name}")).exists(),
            "{name}"
        );
    }
    assert!(!dir.join("cad/mesh_scanforge/mesh.las").exists());
    let report =
        std::fs::read_to_string(dir.join("cad/mesh_scanforge/scanforge-report.txt")).unwrap();
    assert!(report.contains("Destination: AutoCAD"), "{report}");

    // ReCap package: E57 + LAS, no DXF.
    let out = scanforge(
        &["mesh.ply", "--to", "recap", "-u", "m", "-o", "recap"],
        &dir,
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for name in ["mesh.e57", "mesh.las", "scanforge-report.txt"] {
        assert!(
            dir.join(format!("recap/mesh_scanforge/{name}")).exists(),
            "{name}"
        );
    }
    assert!(!dir.join("recap/mesh_scanforge/mesh.dxf").exists());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("ReCap package (E57 + LAS)"), "{stdout}");
    // Mesh faces cannot go into point formats; the CLI says so.
    assert!(stdout.contains("Not convertible:"), "{stdout}");

    // 3ds Max package: GLB + OBJ, no DXF/E57/LAS.
    let out = scanforge(
        &["convert", "mesh.ply", "--to=3dsmax", "-u", "m", "-o", "max"],
        &dir,
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for name in ["mesh.glb", "mesh.obj", "scanforge-report.txt"] {
        assert!(
            dir.join(format!("max/mesh_scanforge/{name}")).exists(),
            "{name}"
        );
    }
    for name in ["mesh.dxf", "mesh.e57", "mesh.las"] {
        assert!(
            !dir.join(format!("max/mesh_scanforge/{name}")).exists(),
            "{name}"
        );
    }
    let glb = std::fs::read(dir.join("max/mesh_scanforge/mesh.glb")).unwrap();
    assert_eq!(&glb[..4], b"glTF");
}

#[test]
fn explicit_format_list_and_dxf_only() {
    let dir = temp_dir("formats");
    std::fs::write(dir.join("mesh.ply"), MESH).unwrap();

    let out = scanforge(
        &["mesh.ply", "-u", "m", "-f", "dxf,obj,glb", "-o", "picked"],
        &dir,
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for name in ["mesh.dxf", "mesh.obj", "mesh.glb", "scanforge-report.txt"] {
        assert!(
            dir.join(format!("picked/mesh_scanforge/{name}")).exists(),
            "{name}"
        );
    }
    assert!(!dir.join("picked/mesh_scanforge/mesh.e57").exists());

    // -f dxf alone is the old DXF-only behavior.
    let out = scanforge(&["mesh.ply", "-u", "m", "-f", "dxf", "-o", "only"], &dir);
    assert_eq!(out.status.code(), Some(0));
    assert!(dir.join("only/mesh_scanforge/mesh.dxf").exists());
    assert!(!dir.join("only/mesh_scanforge/mesh.e57").exists());

    // --to and -f together: formatted conflict, exit 2, no output.
    let out = scanforge(
        &[
            "mesh.ply", "-u", "m", "--to", "autocad", "-f", "dxf", "-o", "both",
        ],
        &dir,
    );
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Choose one"), "{stderr}");
    assert!(stderr.contains("Usage:"), "{stderr}");
    assert!(!dir.join("both/mesh_scanforge").exists());
}

#[test]
fn obj_input_declared_units_and_convert() {
    let dir = temp_dir("obj-input");
    std::fs::write(dir.join("house.obj"), OBJ_MESH).unwrap();
    // Declared units in the OBJ comment: no -u needed, AutoCAD default.
    let out = scanforge(&["house.obj"], &dir);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("Units: meters (declared in file) — output unchanged."),
        "{stdout}"
    );
    assert!(dir.join("house_scanforge/house.dxf").exists());
    assert!(dir.join("house_scanforge/house.e57").exists());

    // Views accept OBJ too (item #7: every hub input format).
    let out = scanforge(
        &[
            "views",
            "house.obj",
            "-u",
            "m",
            "--size",
            "256",
            "-o",
            "objviews",
        ],
        &dir,
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(dir.join("objviews/house_views/house_front.png").exists());
    assert!(dir.join("objviews/house_views/house_front.dxf").exists());
}

#[test]
fn inspect_ply_obj_las_and_quiet() {
    let dir = temp_dir("inspect");
    std::fs::write(dir.join("mesh.ply"), MESH).unwrap();
    std::fs::write(dir.join("house.obj"), OBJ_MESH).unwrap();
    // Produce a real LAS to inspect via the ReCap package
    // (sampling off so the count is the 4 mesh vertices).
    let out = scanforge(
        &[
            "mesh.ply",
            "--to",
            "recap",
            "-u",
            "m",
            "--sample-spacing",
            "off",
            "-o",
            "recap",
            "-q",
        ],
        &dir,
    );
    assert_eq!(out.status.code(), Some(0));

    let out = scanforge(
        &[
            "inspect",
            "mesh.ply",
            "house.obj",
            "recap/mesh_scanforge/mesh.las",
        ],
        &dir,
    );
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    // One-line descriptions (middle-dot metadata line).
    assert!(
        stdout.contains("mesh.ply: mesh · 4 vertices · 4 faces"),
        "{stdout}"
    );
    assert!(
        stdout.contains("house.obj: mesh · 4 vertices · 4 faces"),
        "{stdout}"
    );
    assert!(stdout.contains("units: meters"), "{stdout}");
    assert!(
        stdout.contains("mesh.las: point cloud · 4 vertices"),
        "{stdout}"
    );
    // Detail inventory, indented.
    assert!(stdout.contains("\n  Format: PLY"), "{stdout}");
    assert!(stdout.contains("\n  Format: OBJ"), "{stdout}");
    assert!(stdout.contains("\n  Format: LAS"), "{stdout}");
    assert!(stdout.contains("\n  Declared units: meters"), "{stdout}");

    // -q: exactly one line per file.
    let out = scanforge(&["inspect", "mesh.ply", "house.obj", "-q"], &dir);
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(stdout.lines().count(), 2, "{stdout}");
    assert!(!stdout.contains("Format:"), "{stdout}");

    // Batch continues past a missing file; exit 5 (input unreadable).
    let out = scanforge(&["inspect", "mesh.ply", "nope.ply", "-q"], &dir);
    assert_eq!(out.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&out.stdout).contains("mesh.ply: mesh"));
    assert!(String::from_utf8_lossy(&out.stderr).contains("does not exist"));

    // No input / unknown switch are formatted usage errors.
    let out = scanforge(&["inspect"], &dir);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("scanforge inspect"));
    let out = scanforge(&["inspect", "mesh.ply", "--bogus"], &dir);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn laz_input_converts_and_malformed_laz_errors() {
    let dir = temp_dir("laz");
    // Real LAZ fixture from the repo test files.
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/test-files/test-house-points-meters.laz");
    std::fs::copy(&fixture, dir.join("cloud.laz")).unwrap();

    let out = scanforge(&["inspect", "cloud.laz"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Format: LAZ"), "{stdout}");
    assert!(stdout.contains("2,005"), "{stdout}");

    let out = scanforge(&["convert", "cloud.laz", "--to", "recap", "-u", "m"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(dir.join("cloud_scanforge/cloud.e57").exists());
    assert!(dir.join("cloud_scanforge/cloud.las").exists());
    assert!(dir.join("cloud_scanforge/scanforge-report.txt").exists());

    // Malformed LAZ: formatted error, no job folder.
    std::fs::write(dir.join("scan.laz"), b"LASF not really laszip").unwrap();
    let out = scanforge(&["scan.laz", "-u", "m"], &dir);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("scan.laz"), "{stderr}");
    assert!(!dir.join("scan_scanforge").exists());
}

#[test]
fn sample_spacing_cli_default_off_and_invalid() {
    let dir = temp_dir("sample-spacing");
    std::fs::write(dir.join("mesh.ply"), MESH).unwrap();

    // Default: mesh -> ReCap surface-samples at 5 mm; the summary
    // and report name the spacing and the sampled count.
    let out = scanforge(&["mesh.ply", "--to", "recap", "-u", "m", "-o", "def"], &dir);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("sampled points (5 mm spacing)"), "{stdout}");
    assert!(
        stdout.contains("surface sampling: mesh sampled at 5 mm"),
        "{stdout}"
    );
    let report =
        std::fs::read_to_string(dir.join("def/mesh_scanforge/scanforge-report.txt")).unwrap();
    assert!(
        report.contains("Surface sampling: 5 mm spacing"),
        "{report}"
    );
    // LAS holds far more than the 4 mesh vertices.
    let out = scanforge(&["inspect", "def/mesh_scanforge/mesh.las", "-q"], &dir);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("point cloud"), "{stdout}");
    assert!(!stdout.contains("· 4 vertices"), "{stdout}");
    assert!(stdout.contains("units: meters"), "{stdout}");

    // Bare number = millimeters; off = vertices only.
    let out = scanforge(
        &[
            "mesh.ply",
            "--to",
            "recap",
            "-u",
            "m",
            "--sample-spacing",
            "50",
            "-o",
            "bare",
        ],
        &dir,
    );
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("sampled points (50 mm spacing)"),
        "{stdout}"
    );

    let out = scanforge(
        &[
            "mesh.ply",
            "--to",
            "recap",
            "-u",
            "m",
            "--sample-spacing=off",
            "-o",
            "off",
        ],
        &dir,
    );
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("sampled points"), "{stdout}");
    assert!(stdout.contains("surface sampling is off"), "{stdout}");

    // Invalid spacing: formatted invalid-option error, exit 4.
    let out = scanforge(&["mesh.ply", "-u", "m", "--sample-spacing", "banana"], &dir);
    assert_eq!(out.status.code(), Some(4));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--sample-spacing"), "{stderr}");
    assert!(stderr.contains("Usage:"), "{stderr}");
}
