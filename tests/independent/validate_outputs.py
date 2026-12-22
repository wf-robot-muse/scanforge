#!/usr/bin/env python3
"""Independent-reader validation for ScanForge outputs.

Why this exists: ScanForge's own round-trip tests can pass while the
files are unreadable by real destination software — writer and reader
sharing the same wrong form (the v1.2.0 E57 writer had four spec
defects its own reader mirrored; ReCap rejected the file). This
script validates generated outputs with independent libraries:

    DXF  ezdxf        audit: zero errors, zero repairs; extents
    E57  pye57        (libE57Format — the reference implementation)
    LAS  laspy        count / bounds / RGB / classification
    LAZ  laspy+lazrs  fixture + laspy-written LAZ from ScanForge LAS
    GLB  pygltflib    accessors, POSITION min/max, COLOR_0, texture
    OBJ  trimesh      bounds, faces, vertex colors

Each check runs in a subprocess: a malformed file can make a native
reader abort (lazrs on the pre-fix LAZ fixture tried to allocate
54 GB) and that must report as one FAIL, not kill the whole run.

Outputs are generated fresh with the ScanForge CLI (house mesh ->
all formats, house points -> E57/LAS, textured box -> GLB/OBJ) and
the committed test fixtures are validated as-is. Known model:
house 12.0 x 8.0 x 5.8 m, mesh 133 vertices / 65 faces, points
2,005. Mesh -> point-format counts are asserted as >= mesh vertices
(surface sampling legitimately produces far more); point inputs
must keep their exact count.

Usage:
    pip install ezdxf==1.4.5 pye57==0.5.0 "laspy[lazrs]==2.7.0" \
        pygltflib==1.16.5 trimesh==5.2.6
    cargo build --release -p scanforge-cli
    python3 tests/independent/validate_outputs.py \
        [--scanforge target/release/scanforge] [--fixtures-only] \
        [--keep-workdir DIR]

Exit code 0 only when every check passes.
"""

import argparse
import json
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
TEST_FILES = ROOT / "examples" / "test-files"
HOUSE_DIMS = (12.0, 8.0, 5.8)
HOUSE_POINTS = 2005
TOL = 0.01


def close(a, b, tol=TOL):
    return abs(a - b) <= tol


def dims_close(dims, expected=HOUSE_DIMS, tol=TOL):
    return len(dims) == 3 and all(close(d, e, tol) for d, e in zip(dims, expected))


# ------------------------------------------------------------ workers
# Each worker prints one JSON object: {"ok": bool, "detail": str}.
# They run in subprocesses (see run_check) so native aborts in a
# reader library are contained.

def worker_dxf(path, expect):
    import ezdxf

    doc = ezdxf.readfile(path)
    auditor = doc.audit()
    if auditor.errors or auditor.fixes:
        return False, (
            f"ezdxf audit: {len(auditor.errors)} errors, "
            f"{len(auditor.fixes)} fixes; first: "
            f"{(auditor.errors + auditor.fixes)[0].message}"
        )
    entities = list(doc.modelspace())
    if not entities:
        return False, "no modelspace entities"
    ext_min, ext_max = doc.header["$EXTMIN"], doc.header["$EXTMAX"]
    dims = [ext_max[i] - ext_min[i] for i in range(3)]
    if expect.get("dims") and not dims_close(dims, expect["dims"], tol=0.05):
        return False, f"extents dims {dims} != {expect['dims']}"
    types = sorted({e.dxftype() for e in entities})
    return True, f"{len(entities)} entities {types}, dims {[round(d,3) for d in dims]}, audit clean"


def worker_e57(path, expect):
    import pye57

    e57 = pye57.E57(path)
    if e57.scan_count < 1:
        return False, "no scans in E57"
    data = e57.read_scan(0, colors=True, ignore_missing_fields=True)
    xs, ys, zs = data["cartesianX"], data["cartesianY"], data["cartesianZ"]
    count = len(xs)
    if expect.get("exact_count") and count != expect["exact_count"]:
        return False, f"point count {count} != {expect['exact_count']}"
    if expect.get("min_count") and count < expect["min_count"]:
        return False, f"point count {count} < {expect['min_count']}"
    dims = [float(max(a) - min(a)) for a in (xs, ys, zs)]
    if expect.get("dims") and not dims_close(dims, expect["dims"]):
        return False, f"dims {dims} != {expect['dims']}"
    color_keys = [k for k in data if k.startswith("color")]
    if expect.get("color") and not color_keys:
        return False, f"no color fields (keys: {sorted(data)})"
    detail = f"{count} points, dims {[round(d,3) for d in dims]}"
    if color_keys:
        detail += f", color fields {color_keys}"
    return True, detail


def worker_las(path, expect):
    import laspy

    las = laspy.read(path)
    count = int(las.header.point_count)
    if expect.get("exact_count") and count != expect["exact_count"]:
        return False, f"point count {count} != {expect['exact_count']}"
    if expect.get("min_count") and count < expect["min_count"]:
        return False, f"point count {count} < {expect['min_count']}"
    dims = [float(las.header.maxs[i] - las.header.mins[i]) for i in range(3)]
    if expect.get("dims") and not dims_close(dims, expect["dims"]):
        return False, f"dims {dims} != {expect['dims']}"
    names = list(las.point_format.dimension_names)
    if expect.get("color") and "red" not in names:
        return False, f"no RGB dimensions ({names})"
    if expect.get("color") and int(las.red.max()) == 0:
        return False, "RGB present but all zero"
    detail = f"{count} points, dims {[round(d,3) for d in dims]}"
    if "classification" in names:
        detail += f", classification values {sorted(set(las.classification.tolist()))[:8]}"
    return True, detail


def worker_glb(path, expect):
    from pygltflib import GLTF2

    gltf = GLTF2().load_binary(path)
    if not gltf.meshes or not gltf.meshes[0].primitives:
        return False, "no mesh primitives"
    prim = gltf.meshes[0].primitives[0]
    pos = gltf.accessors[prim.attributes.POSITION]
    dims = [pos.max[i] - pos.min[i] for i in range(3)]
    if expect.get("dims") and not dims_close(dims, expect["dims"]):
        return False, f"POSITION dims {dims} != {expect['dims']}"
    if expect.get("color") and prim.attributes.COLOR_0 is None:
        return False, "no COLOR_0 attribute"
    if expect.get("texture"):
        materials = gltf.materials or []
        has_texture = any(
            m.pbrMetallicRoughness
            and m.pbrMetallicRoughness.baseColorTexture is not None
            for m in materials
        )
        if not has_texture or not gltf.images:
            return False, "no embedded baseColorTexture image"
    return True, (
        f"{pos.count} vertices, dims {[round(d,3) for d in dims]}, "
        f"COLOR_0={'yes' if prim.attributes.COLOR_0 is not None else 'no'}, "
        f"images={len(gltf.images or [])}"
    )


def worker_obj(path, expect):
    import trimesh

    loaded = trimesh.load(path, process=False)
    if hasattr(loaded, "geometry"):  # Scene: one geometry per material
        geoms = list(loaded.geometry.values())
        if not geoms:
            return False, "empty scene"
    else:
        geoms = [loaded]
    lo = [min(float(g.bounds[0][i]) for g in geoms) for i in range(3)]
    hi = [max(float(g.bounds[1][i]) for g in geoms) for i in range(3)]
    dims = [hi[i] - lo[i] for i in range(3)]
    vertices = sum(len(g.vertices) for g in geoms)
    faces = sum(len(g.faces) for g in geoms)
    kinds = sorted({getattr(g.visual, "kind", None) for g in geoms} - {None})
    if expect.get("dims") and not dims_close(dims, expect["dims"]):
        return False, f"dims {dims} != {expect['dims']}"
    if expect.get("faces") and faces < expect["faces"]:
        return False, f"faces {faces} < {expect['faces']}"
    if expect.get("color") and not ({"vertex", "face", "texture"} & set(kinds)):
        return False, f"no vertex/face/texture color (visual kinds={kinds})"
    return True, (
        f"{vertices} vertices, {faces} faces, "
        f"dims {[round(d,3) for d in dims]}, visual={kinds}"
    )


WORKERS = {
    "dxf": worker_dxf,
    "e57": worker_e57,
    "las": worker_las,
    "laz": worker_las,
    "glb": worker_glb,
    "obj": worker_obj,
}


def run_worker(kind, path, expect):
    try:
        ok, detail = WORKERS[kind](path, expect)
    except Exception as exc:  # reader rejected the file
        first_line = str(exc).strip().splitlines()[0] if str(exc).strip() else ""
        ok, detail = False, f"{type(exc).__name__}: {first_line}"
    print(json.dumps({"ok": ok, "detail": detail}))
    return 0


def run_check(name, kind, path, expect, results):
    """Run one check in a subprocess; native aborts become FAILs."""
    if not Path(path).exists():
        results.append((name, False, f"missing file: {path}"))
        return
    try:
        proc = subprocess.run(
            [sys.executable, __file__, "--worker", kind, str(path),
             json.dumps(expect)],
            capture_output=True, text=True, timeout=300,
        )
    except subprocess.TimeoutExpired:
        results.append((name, False, "reader timed out (300 s)"))
        return
    line = proc.stdout.strip().splitlines()[-1] if proc.stdout.strip() else ""
    try:
        verdict = json.loads(line)
        results.append((name, bool(verdict["ok"]), verdict["detail"]))
    except (json.JSONDecodeError, KeyError):
        tail = (proc.stderr or proc.stdout).strip().splitlines()
        detail = tail[-1] if tail else f"exit {proc.returncode}, no output"
        results.append(
            (name, False, f"reader crashed (exit {proc.returncode}): {detail}")
        )


# ------------------------------------------------------------- driver

def generate_outputs(scanforge, workdir):
    """Fresh outputs from the CLI; returns {label: path}."""
    mesh = TEST_FILES / "test-house-mesh-meters.ply"
    points = TEST_FILES / "test-house-points-meters.las"
    textured = TEST_FILES / "test-textured-box-meters.obj"
    jobs = [
        # 50mm test spacing: default 5mm would sample ~19.6M points.
        [scanforge, "convert", str(mesh), "-f", "dxf,obj,glb,e57,las",
         "--sample-spacing", "50mm",
         "-o", str(workdir)],
        [scanforge, "convert", str(points), "-f", "e57,las,dxf",
         "-u", "m", "-o", str(workdir)],
        [scanforge, "convert", str(textured), "-f", "glb,obj",
         "-u", "m", "-o", str(workdir)],
    ]
    for cmd in jobs:
        proc = subprocess.run(cmd, capture_output=True, text=True)
        if proc.returncode != 0:
            raise RuntimeError(
                f"ScanForge failed: {' '.join(cmd)}\n{proc.stdout}\n{proc.stderr}"
            )
    mesh_job = workdir / "test-house-mesh-meters_scanforge"
    points_job = workdir / "test-house-points-meters_scanforge"
    textured_job = workdir / "test-textured-box-meters_scanforge"
    return {
        "mesh_dxf": mesh_job / "test-house-mesh-meters.dxf",
        "mesh_obj": mesh_job / "test-house-mesh-meters.obj",
        "mesh_glb": mesh_job / "test-house-mesh-meters.glb",
        "mesh_e57": mesh_job / "test-house-mesh-meters.e57",
        "mesh_las": mesh_job / "test-house-mesh-meters.las",
        "points_e57": points_job / "test-house-points-meters.e57",
        "points_las": points_job / "test-house-points-meters.las",
        "points_dxf": points_job / "test-house-points-meters.dxf",
        "textured_glb": textured_job / "test-textured-box-meters.glb",
        "textured_obj": textured_job / "test-textured-box-meters.obj",
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--scanforge", default=str(ROOT / "target/release/scanforge"))
    parser.add_argument("--fixtures-only", action="store_true",
                        help="validate committed fixtures only, no CLI run")
    parser.add_argument("--keep-workdir", default=None,
                        help="directory for generated outputs (default: temp)")
    parser.add_argument("--worker", nargs=3, metavar=("KIND", "PATH", "EXPECT_JSON"),
                        help=argparse.SUPPRESS)
    args = parser.parse_args()

    if args.worker:
        kind, path, expect = args.worker
        return run_worker(kind, path, json.loads(expect))

    results = []
    house = {"dims": list(HOUSE_DIMS), "color": True}

    # Committed fixtures, as-is.
    run_check("fixture E57 (pye57/libE57Format)", "e57",
              TEST_FILES / "test-house-points-meters.e57",
              {**house, "exact_count": HOUSE_POINTS}, results)
    run_check("fixture LAS (laspy)", "las",
              TEST_FILES / "test-house-points-meters.las",
              {**house, "exact_count": HOUSE_POINTS}, results)
    run_check("fixture LAZ (laspy/lazrs)", "laz",
              TEST_FILES / "test-house-points-meters.laz",
              {**house, "exact_count": HOUSE_POINTS}, results)
    run_check("fixture GLB (pygltflib)", "glb",
              TEST_FILES / "test-house-mesh-meters.glb", house, results)
    run_check("fixture OBJ (trimesh)", "obj",
              TEST_FILES / "test-house-mesh-meters.obj",
              {**house, "faces": 65}, results)
    run_check("fixture MeshLab GLB (pygltflib)", "glb",
              TEST_FILES / "meshlab-mesh.glb",
              {"dims": [2.0, 1.0, 0.5], "color": True, "texture": True}, results)

    if not args.fixtures_only:
        if not Path(args.scanforge).exists():
            print(f"FAIL: ScanForge binary not found: {args.scanforge} "
                  f"(build it: cargo build --release -p scanforge-cli)")
            return 1
        workdir = Path(args.keep_workdir) if args.keep_workdir else Path(
            tempfile.mkdtemp(prefix="scanforge-independent-"))
        workdir.mkdir(parents=True, exist_ok=True)
        print(f"generated outputs in {workdir}")
        out = generate_outputs(args.scanforge, workdir)
        run_check("mesh->DXF (ezdxf audit)", "dxf", out["mesh_dxf"],
                  {"dims": list(HOUSE_DIMS)}, results)
        run_check("points->DXF (ezdxf audit)", "dxf", out["points_dxf"],
                  {"dims": list(HOUSE_DIMS)}, results)
        run_check("mesh->OBJ (trimesh)", "obj", out["mesh_obj"],
                  {**house, "faces": 65}, results)
        run_check("mesh->GLB (pygltflib)", "glb", out["mesh_glb"], house, results)
        run_check("textured->GLB (pygltflib)", "glb", out["textured_glb"],
                  {"dims": [2.0, 1.0, 1.0], "texture": True}, results)
        run_check("textured->OBJ (trimesh)", "obj", out["textured_obj"],
                  {"dims": [2.0, 1.0, 1.0]}, results)
        # Mesh -> point formats: surface sampling may legitimately
        # produce millions; require at least the mesh vertices and
        # correct bounds/color. Point input: exact count.
        run_check("mesh->E57 (pye57/libE57Format)", "e57", out["mesh_e57"],
                  {**house, "min_count": 133}, results)
        run_check("points->E57 (pye57/libE57Format)", "e57", out["points_e57"],
                  {**house, "exact_count": HOUSE_POINTS}, results)
        run_check("mesh->LAS (laspy)", "las", out["mesh_las"],
                  {**house, "min_count": 133}, results)
        run_check("points->LAS (laspy)", "las", out["points_las"],
                  {**house, "exact_count": HOUSE_POINTS}, results)
        # LAZ: ScanForge writes LAS, not LAZ. Prove the LAS output
        # survives LASzip compression via lazrs round-trip.
        laz_path = workdir / "points-roundtrip.laz"
        try:
            import laspy

            laspy.read(str(out["points_las"])).write(str(laz_path))
            run_check("points LAS->LAZ round-trip (lazrs)", "laz", laz_path,
                      {**house, "exact_count": HOUSE_POINTS}, results)
        except Exception as exc:
            results.append(("points LAS->LAZ round-trip (lazrs)", False,
                            f"{type(exc).__name__}: {exc}"))

    print()
    failed = 0
    for name, ok, detail in results:
        print(f"{'PASS' if ok else 'FAIL'}  {name}: {detail}")
        failed += 0 if ok else 1
    print(f"\n{len(results) - failed}/{len(results)} independent-reader checks passed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
