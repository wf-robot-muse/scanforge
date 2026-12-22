#!/usr/bin/env python3
"""Regenerate ScanForge test fixtures deterministically (stdlib only).

What this script owns (safe to run any time, byte-stable output):

* ``examples/test-files/test-texture.png`` — 256x256 orange/slate
  checker (32 px cells) with a diagonal brightness gradient, so
  texture orientation/scale errors are visible at a glance. The
  textured-box OBJ/MTL reference it by the same file name, so no
  reference updates are needed when it changes.
* MeshLab-style reference fixtures (item #6), hand-crafted to
  MeshLab/VCGLIB export conventions — NOT produced by ScanForge, so
  they test ScanForge against an independent producer's habits:
    - ``meshlab-quality-mesh.ply``  vertex normals + RGBA + `quality`
      scalar field, face `quality` scalar field, VCGLIB comment.
    - ``meshlab-points.ply``        point cloud, normals + RGBA +
      `quality` (MeshLab surface-sampling style output).
    - ``meshlab-groups.obj`` (+ ``meshlab-groups.mtl``,
      ``meshlab-texture.png``)     `g` groups, `usemtl` materials,
      vt/vn, map_Kd texture reference.
    - ``meshlab-mesh.glb``          hand-built glTF binary (vertex
      colors, material, embedded PNG texture) — independent of the
      ScanForge GLB writer.
* PlyForge -> ScanForge comment rename in the example/test text
  files (and the binary house-points PLY header comment).

What it does NOT do by default: regenerate the derived house
fixtures (OBJ/GLB/E57/LAS/LAZ) — those come out of ScanForge itself
and must only be regenerated from a build whose writers pass the
independent-reader validation (tests/independent/validate_outputs.py).
With ``--derived --scanforge <path-to-binary>`` it does that too:
OBJ/GLB from the house mesh PLY, E57/LAS from a 2,005-point subset
job, and LAZ via laspy+laszip if importable (ScanForge writes LAS,
not LAZ; the .laz fixture exists to test LAZ *input*).

Usage:
    python3 scripts/generate-test-fixtures.py [--derived --scanforge ./target/release/scanforge]
"""

import argparse
import json
import struct
import subprocess
import sys
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TEST_FILES = ROOT / "examples" / "test-files"


# ---------------------------------------------------------------- PNG

def png_bytes(width, height, pixel_fn):
    """Minimal RGB PNG encoder (filter 0 rows, zlib)."""
    raw = bytearray()
    for y in range(height):
        raw.append(0)
        for x in range(width):
            raw.extend(pixel_fn(x, y))

    def chunk(kind, data):
        return (
            struct.pack(">I", len(data))
            + kind
            + data
            + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)
        )

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
        + chunk(b"IEND", b"")
    )


def checker_texture(size=256, cell=32):
    orange = (249, 115, 22)
    slate = (71, 85, 105)

    def pixel(x, y):
        base = orange if ((x // cell) + (y // cell)) % 2 == 0 else slate
        # Diagonal gradient 0.75x..1.0x so flips/rotations show.
        scale = 0.75 + 0.25 * (x + y) / (2 * (size - 1))
        return tuple(min(255, round(c * scale)) for c in base)

    return png_bytes(size, size, pixel)


# ------------------------------------------------------- MeshLab PLY

# A 2.0 x 1.0 x 0.5 m box (8 corners, 12 triangles) — known size,
# distinct per-vertex quality values so retention is checkable.
BOX_CORNERS = [
    (0.0, 0.0, 0.0), (2.0, 0.0, 0.0), (2.0, 1.0, 0.0), (0.0, 1.0, 0.0),
    (0.0, 0.0, 0.5), (2.0, 0.0, 0.5), (2.0, 1.0, 0.5), (0.0, 1.0, 0.5),
]
BOX_TRIS = [
    (0, 2, 1), (0, 3, 2),      # bottom
    (4, 5, 6), (4, 6, 7),      # top
    (0, 1, 5), (0, 5, 4),      # front
    (1, 2, 6), (1, 6, 5),      # right
    (2, 3, 7), (2, 7, 6),      # back
    (3, 0, 4), (3, 4, 7),      # left
]
BOX_COLORS = [
    (255, 0, 0), (0, 255, 0), (0, 0, 255), (255, 255, 0),
    (255, 0, 255), (0, 255, 255), (128, 128, 128), (255, 128, 0),
]
BOX_QUALITY = [0.10, 0.20, 0.30, 0.40, 0.50, 0.60, 0.70, 0.80]
FACE_QUALITY = [round(0.05 * (i + 1), 2) for i in range(len(BOX_TRIS))]


def meshlab_quality_mesh_ply():
    lines = [
        "ply",
        "format ascii 1.0",
        "comment VCGLIB generated",
        "comment units: meters",
        f"element vertex {len(BOX_CORNERS)}",
        "property float x",
        "property float y",
        "property float z",
        "property float nx",
        "property float ny",
        "property float nz",
        "property uchar red",
        "property uchar green",
        "property uchar blue",
        "property uchar alpha",
        "property float quality",
        f"element face {len(BOX_TRIS)}",
        "property list uchar int vertex_indices",
        "property float quality",
        "end_header",
    ]
    for (x, y, z), (r, g, b), q in zip(BOX_CORNERS, BOX_COLORS, BOX_QUALITY):
        # Corner normals pointing away from box center (MeshLab-like).
        nx, ny, nz = x - 1.0, y - 0.5, z - 0.25
        length = (nx * nx + ny * ny + nz * nz) ** 0.5
        lines.append(
            f"{x} {y} {z} {nx/length:.6f} {ny/length:.6f} {nz/length:.6f} "
            f"{r} {g} {b} 255 {q}"
        )
    for tri, q in zip(BOX_TRIS, FACE_QUALITY):
        lines.append(f"3 {tri[0]} {tri[1]} {tri[2]} {q}")
    return ("\n".join(lines) + "\n").encode()


def meshlab_points_ply():
    # 5x4 grid on z=0 plane, 0.5 m spacing: 2.0 x 1.5 m extent.
    points = []
    for iy in range(4):
        for ix in range(5):
            points.append((ix * 0.5, iy * 0.5, 0.0))
    lines = [
        "ply",
        "format ascii 1.0",
        "comment VCGLIB generated",
        "comment units: meters",
        f"element vertex {len(points)}",
        "property float x",
        "property float y",
        "property float z",
        "property float nx",
        "property float ny",
        "property float nz",
        "property uchar red",
        "property uchar green",
        "property uchar blue",
        "property uchar alpha",
        "property float quality",
        "element face 0",
        "property list uchar int vertex_indices",
        "end_header",
    ]
    for i, (x, y, z) in enumerate(points):
        quality = round(0.01 * (i + 1), 2)
        lines.append(f"{x} {y} {z} 0 0 1 200 100 50 255 {quality}")
    return ("\n".join(lines) + "\n").encode()


# ------------------------------------------------------- MeshLab OBJ

def meshlab_groups_obj():
    # Two groups (walls/roof), two materials, vt + vn, texture on roof.
    # Geometry: 2x1 walls quad at z 0..1 (y=0 plane) + roof quad.
    return """\
# MeshLab-style OBJ export (hand-crafted reference fixture)
# units: meters
mtllib meshlab-groups.mtl
v 0 0 0
v 2 0 0
v 2 0 1
v 0 0 1
v 0 1 1
v 2 1 1
vt 0 0
vt 1 0
vt 1 1
vt 0 1
vn 0 -1 0
vn 0 0.447214 0.894427
g walls
usemtl wall_material
f 1/1/1 2/2/1 3/3/1 4/4/1
g roof
usemtl roof_material
f 4/1/2 3/2/2 6/3/2 5/4/2
""".encode()


def meshlab_groups_mtl():
    return """\
# MeshLab-style material library (hand-crafted reference fixture)
newmtl wall_material
Kd 0.91 0.86 0.78
illum 2
newmtl roof_material
Kd 0.55 0.25 0.18
illum 2
map_Kd meshlab-texture.png
""".encode()


# ------------------------------------------------------- MeshLab GLB

def meshlab_mesh_glb(texture_png):
    """Hand-built GLB: box positions, vertex colors, UVs, one
    material with embedded texture. Independent of ScanForge."""
    positions = [c for corner in BOX_CORNERS for c in corner]
    colors = []
    for r, g, b in BOX_COLORS:
        colors.extend([r / 255.0, g / 255.0, b / 255.0])
    uvs = [0, 0, 1, 0, 1, 1, 0, 1, 0, 0, 1, 0, 1, 1, 0, 1]
    indices = [i for tri in BOX_TRIS for i in tri]

    def pack(fmt, values):
        return struct.pack("<" + fmt * len(values), *values)

    blobs = [
        pack("f", positions),
        pack("f", colors),
        pack("f", uvs),
        pack("I", indices),
        texture_png,
    ]
    buffer = bytearray()
    views = []
    for blob in blobs:
        while len(buffer) % 4:
            buffer.append(0)
        views.append({"buffer": 0, "byteOffset": len(buffer), "byteLength": len(blob)})
        buffer.extend(blob)
    mins = [min(c[a] for c in BOX_CORNERS) for a in range(3)]
    maxs = [max(c[a] for c in BOX_CORNERS) for a in range(3)]
    gltf = {
        "asset": {"version": "2.0", "generator": "hand-crafted MeshLab-style fixture"},
        "scene": 0,
        "scenes": [{"nodes": [0]}],
        "nodes": [{"mesh": 0, "name": "meshlab-box"}],
        "meshes": [{
            "primitives": [{
                "attributes": {"POSITION": 0, "COLOR_0": 1, "TEXCOORD_0": 2},
                "indices": 3,
                "material": 0,
            }]
        }],
        "materials": [{
            "name": "meshlab_material",
            "pbrMetallicRoughness": {
                "baseColorFactor": [0.8, 0.8, 0.8, 1.0],
                "baseColorTexture": {"index": 0},
            },
        }],
        "textures": [{"source": 0}],
        "images": [{"bufferView": 4, "mimeType": "image/png", "name": "meshlab-texture"}],
        "accessors": [
            {"bufferView": 0, "componentType": 5126, "count": 8, "type": "VEC3",
             "min": mins, "max": maxs},
            {"bufferView": 1, "componentType": 5126, "count": 8, "type": "VEC3"},
            {"bufferView": 2, "componentType": 5126, "count": 8, "type": "VEC2"},
            {"bufferView": 3, "componentType": 5125, "count": len(indices), "type": "SCALAR"},
        ],
        "bufferViews": views,
        "buffers": [{"byteLength": len(buffer)}],
    }
    json_bytes = json.dumps(gltf, separators=(",", ":")).encode()
    json_bytes += b" " * (-len(json_bytes) % 4)
    bin_bytes = bytes(buffer)
    bin_bytes += b"\x00" * (-len(bin_bytes) % 4)
    total = 12 + 8 + len(json_bytes) + 8 + len(bin_bytes)
    return (
        struct.pack("<III", 0x46546C67, 2, total)
        + struct.pack("<II", len(json_bytes), 0x4E4F534A)
        + json_bytes
        + struct.pack("<II", len(bin_bytes), 0x004E4942)
        + bin_bytes
    )


# ------------------------------------------------------------- rename

def rename_plyforge_comments():
    changed = []
    for path in sorted((ROOT / "examples").rglob("*")):
        if not path.is_file() or path.suffix.lower() in {".png", ".glb", ".e57", ".las", ".laz"}:
            continue
        data = path.read_bytes()
        if b"PlyForge" not in data:
            continue
        if path.suffix.lower() == ".ply" and b"binary" in data[:200]:
            # Binary PLY: replace only inside the header (before
            # end_header) so the payload bytes are untouched.
            head, sep, tail = data.partition(b"end_header")
            data = head.replace(b"PlyForge", b"ScanForge") + sep + tail
        else:
            data = data.replace(b"PlyForge", b"ScanForge")
        path.write_bytes(data)
        changed.append(str(path.relative_to(ROOT)))
    return changed


# ------------------------------------------------------------ derived

def regenerate_derived(scanforge):
    """Regenerate house OBJ/GLB/E57/LAS (+LAZ via laspy) fixtures
    from a ScanForge binary. Only run with a build that passes
    tests/independent/validate_outputs.py."""
    import shutil
    import tempfile

    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        mesh = TEST_FILES / "test-house-mesh-meters.ply"
        subprocess.run(
            [scanforge, "convert", str(mesh), "-f", "obj,glb", "-o", str(tmp)],
            check=True,
        )
        job = tmp / "test-house-mesh-meters_scanforge"
        shutil.copy(job / "test-house-mesh-meters.obj", TEST_FILES)
        shutil.copy(job / "test-house-mesh-meters.glb", TEST_FILES)
        mtl = job / "test-house-mesh-meters.mtl"
        if mtl.exists():  # OBJ references it via mtllib; keep together
            shutil.copy(mtl, TEST_FILES)
        # E57/LAS point fixtures: convert the existing LAS (2,005
        # points) so counts stay stable.
        points = TEST_FILES / "test-house-points-meters.las"
        subprocess.run(
            [scanforge, "convert", str(points), "-f", "e57,las", "-u", "m",
             "-o", str(tmp)],
            check=True,
        )
        job = tmp / "test-house-points-meters_scanforge"
        shutil.copy(job / "test-house-points-meters.e57", TEST_FILES)
        shutil.copy(job / "test-house-points-meters.las", TEST_FILES)
    try:
        import laspy

        las = laspy.read(str(TEST_FILES / "test-house-points-meters.las"))
        las.write(str(TEST_FILES / "test-house-points-meters.laz"))
        print("LAZ regenerated via laspy")
    except ImportError:
        print("laspy not importable: LAZ fixture left as-is", file=sys.stderr)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--derived", action="store_true",
                        help="also regenerate derived house fixtures")
    parser.add_argument("--scanforge", default="./target/release/scanforge",
                        help="ScanForge binary for --derived")
    args = parser.parse_args()

    texture = checker_texture()
    outputs = {
        "test-texture.png": texture,
        "meshlab-texture.png": checker_texture(size=64, cell=16),
        "meshlab-quality-mesh.ply": meshlab_quality_mesh_ply(),
        "meshlab-points.ply": meshlab_points_ply(),
        "meshlab-groups.obj": meshlab_groups_obj(),
        "meshlab-groups.mtl": meshlab_groups_mtl(),
        "meshlab-mesh.glb": meshlab_mesh_glb(checker_texture(size=64, cell=16)),
    }
    for name, data in outputs.items():
        (TEST_FILES / name).write_bytes(data)
        print(f"wrote examples/test-files/{name} ({len(data)} bytes)")
    for path in rename_plyforge_comments():
        print(f"PlyForge -> ScanForge comments: {path}")
    if args.derived:
        regenerate_derived(args.scanforge)
        print("derived house fixtures regenerated")


if __name__ == "__main__":
    main()
