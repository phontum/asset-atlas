"""Asset Atlas's Unreal 4 source reader: a thin driver around uasset2blend (MIT, pinned by
tools/ue-convert/build.mjs).

The CUE4Parse converter only decodes the Unreal 5 layout of an uncooked mesh's source geometry.
Meshes last saved by Unreal 4.26/4.27 keep it as zlib-compressed FMeshDescription bulk data in the
older layout, which uasset2blend reads. This driver writes what the app reads from the CUE4Parse
converter, so everything after it (material lookup, the Unity export) is shared:

  Meshes/<SM>.glb, Meshes/<SM>_LOD<n>.glb   metres, glTF axes = Unreal (X, Z, Y), as CUE4Parse writes
  <folder>/<T>.png                          a texture's source image (the app caches and places them)

Material properties are not written here: the app asks the CUE4Parse converter for them, which reads
Unreal 4 and 5 material packages alike in the format the app already parses.

  python -I ue4src.py <lib> mesh <SM.uasset> <out>
  python -I ue4src.py <lib> textures <folder> <T.uasset>...

<lib> is the folder holding the pinned uasset2blend package; -I keeps the working directory and
the environment out of the import path. Each command prints one JSON object on stdout. A mesh that
can't be read exits 1 with the reason on stderr; textures fail one at a time, in the JSON.
"""

from __future__ import annotations

import json
import os
import struct
import sys

# Unreal (X, Y, Z) -> glTF (X, Z, Y), in metres: the CUE4Parse converter's convention, so meshes from
# both readers face the same way in one project. uasset2blend's default is (Y, Z, -X), a 90 degree
# turn from it. build_glb settles the winding against the normals after the transform.
AXES = ((0, 1), (2, 1), (1, 1))
SCALE = 0.01


def is_ue5(path: str) -> bool:
    """Package saved by Unreal 5 (legacy file version -8 or lower), from the first 8 bytes."""
    with open(path, "rb") as f:
        head = f.read(8)
    return len(head) == 8 and struct.unpack_from("<i", head, 4)[0] <= -8


def section_materials(mesh, description) -> list:
    """The material slot of each polygon group of LOD 0, as Unreal resolves it: the SectionInfoMap
    entry for (LOD 0, section) when there is one, else the slot whose imported name matches the
    group's, else the slot with the group's index."""
    names = description.group_names()
    table = {}
    infos = mesh.properties.get("SectionInfoMap")
    entries = infos.get("Map") if infos is not None and hasattr(infos, "get") else None
    if isinstance(entries, dict):
        for key, entry in entries.items():
            # FMeshSectionInfoMap keys are (LOD << 16) | section.
            if isinstance(key, int) and key >> 16 == 0 and hasattr(entry, "get"):
                index = entry.get("MaterialIndex")
                if isinstance(index, int) and 0 <= index < len(mesh.slots):
                    table[key & 0xFFFF] = mesh.slots[index]
    return [table.get(group) or mesh.slot_for_group(name, group) for group, name in enumerate(names)]


def cmd_mesh(path: str, out: str) -> dict:
    from uasset2blend import Package, read_static_mesh
    from uasset2blend.gltf import GltfMaterial, Transform, build_glb

    if is_ue5(path):
        raise SystemExit(f"{os.path.basename(path)} was saved by Unreal 5; use the CUE4Parse converter")
    mesh = read_static_mesh(Package.load(path))
    meshes = os.path.join(out, "Meshes")
    os.makedirs(meshes, exist_ok=True)
    transform = Transform(SCALE, AXES)
    groups = []
    lods = []
    for lod in range(mesh.lod_count()):
        description = mesh.mesh_description(lod)
        slots = section_materials(mesh, description)
        names = description.group_names()
        materials = [GltfMaterial(slot.material or names[i]) if slot else None for i, slot in enumerate(slots)]
        glb = build_glb(description, mesh.name, materials, transform, vertex_colors=True)
        target = os.path.join(meshes, mesh.name + (f"_LOD{lod}" if lod else "") + ".glb")
        with open(target, "wb") as f:
            f.write(glb)
        lods.append(target)
        if lod == 0:
            counts = [0] * len(names)
            for *_, polygon in description.triangles:
                group = description.polygon_group[polygon] if polygon < len(description.polygon_group) else 0
                if group < len(counts):
                    counts[group] += 1
            groups = [
                {"name": name, "triangles": counts[i], "material": slots[i].material if slots[i] else None}
                for i, name in enumerate(names)
            ]
    # Every slot's material, for the material lookup: also those no LOD 0 section uses.
    materials = []
    for slot in mesh.slots:
        if slot.material and slot.material_path and slot.material_path not in [m["path"] for m in materials]:
            materials.append({"name": slot.material, "path": slot.material_path})
    return {"mesh": mesh.name, "lods": lods, "groups": groups, "materials": materials}


def cmd_textures(folder: str, paths: list[str]) -> dict:
    from uasset2blend import Package, read_texture

    os.makedirs(folder, exist_ok=True)
    written, ue5, failed = {}, [], {}
    for path in paths:
        name = os.path.splitext(os.path.basename(path))[0]
        try:
            if is_ue5(path):
                ue5.append(path)
                continue
            target = os.path.join(folder, name + ".png")
            png = read_texture(Package.load(path)).png()
            with open(target + ".part", "wb") as f:
                f.write(png)
            os.replace(target + ".part", target)
            written[name] = target
        except Exception as e:  # one texture doesn't cost the others
            failed[path] = f"{type(e).__name__}: {e}"[:300]
    return {"written": written, "ue5": ue5, "failed": failed}


def main(argv: list[str]) -> int:
    if len(argv) < 2:
        print(__doc__, file=sys.stderr)
        return 2
    lib, command, rest = argv[0], argv[1], argv[2:]
    sys.path.insert(0, lib)
    try:
        if command == "mesh" and len(rest) == 2:
            result = cmd_mesh(rest[0], rest[1])
        elif command == "textures" and len(rest) >= 1:
            result = cmd_textures(rest[0], rest[1:])
        elif command == "--version":
            import uasset2blend
            result = {"uasset2blend": uasset2blend.__version__}
        else:
            print(__doc__, file=sys.stderr)
            return 2
    except SystemExit as e:
        print(str(e), file=sys.stderr)
        return 1
    except Exception as e:
        print(f"{type(e).__name__}: {e}", file=sys.stderr)
        return 1
    json.dump(result, sys.stdout)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
