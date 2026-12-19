using System.Collections.Generic;
using System.IO;
using System.Linq;
using UnityEditor;

namespace AssetAtlas.Bridge
{
    /// <summary>Sets texture import types from the export's manifest, and builds materials and the
    /// prefab once the export's files are imported.</summary>
    public class AtlasPostprocessor : AssetPostprocessor
    {
        static readonly HashSet<string> Pending = new HashSet<string>();

        /// <summary>The manifest of the export folder <paramref name="assetPath"/> belongs to, if any:
        /// looked for in the file's folder and its parent (textures and meshes sit one level down).</summary>
        internal static string ManifestFor(string assetPath)
        {
            var dir = Path.GetDirectoryName(assetPath);
            for (var i = 0; i < 2 && !string.IsNullOrEmpty(dir); i++, dir = Path.GetDirectoryName(dir))
            {
                var found = Directory.GetFiles(dir, "*" + AtlasManifest.Suffix).FirstOrDefault();
                if (found != null) return found.Replace('\\', '/');
            }
            return null;
        }

        void OnPreprocessTexture()
        {
            var manifestPath = ManifestFor(assetPath);
            if (manifestPath == null) return;
            var m = AtlasManifest.Load(manifestPath);
            if (m?.textures == null) return;
            var root = Path.GetDirectoryName(manifestPath).Replace('\\', '/') + "/";
            var t = m.textures.FirstOrDefault(x => root + x.file == assetPath);
            if (t == null) return;
            var importer = (TextureImporter)assetImporter;
            // Fab source art is often 4K; the default 2048 cap would halve it silently.
            importer.maxTextureSize = 8192;
            switch (t.kind)
            {
                case "normal":
                    importer.textureType = TextureImporterType.NormalMap;
                    break;
                case "mask":
                    importer.textureType = TextureImporterType.Default;
                    importer.sRGBTexture = false;
                    break;
                default:
                    importer.textureType = TextureImporterType.Default;
                    importer.sRGBTexture = true;
                    break;
            }
        }

        static void OnPostprocessAllAssets(string[] imported, string[] deleted, string[] moved, string[] movedFrom)
        {
            foreach (var path in imported)
            {
                // Only the export's own inputs: building writes .mat and .prefab files, which must not
                // schedule another build.
                if (!(path.EndsWith(AtlasManifest.Suffix) || path.EndsWith(".glb") || path.EndsWith(".fbx") || path.EndsWith(".png"))) continue;
                var manifest = path.EndsWith(AtlasManifest.Suffix) ? path : ManifestFor(path);
                if (manifest == null || !Pending.Add(manifest)) continue;
                EditorApplication.delayCall += () =>
                {
                    Pending.Remove(manifest);
                    AtlasBuilder.Build(manifest);
                };
            }
        }
    }
}
