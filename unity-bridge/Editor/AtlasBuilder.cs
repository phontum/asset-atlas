using System;
using System.IO;
using System.Linq;
using UnityEditor;
using UnityEngine;
using UnityEngine.Rendering;
using Object = UnityEngine.Object;

namespace AssetAtlas.Bridge
{
    /// <summary>Builds the materials and the prefab of one export from its manifest.</summary>
    public static class AtlasBuilder
    {
        enum Pipeline { Hdrp, Urp, Builtin }

        [MenuItem("Assets/Asset Atlas/Rebuild Materials and Prefab", true)]
        static bool CanRebuild() =>
            Selection.activeObject != null &&
            AssetDatabase.GetAssetPath(Selection.activeObject).EndsWith(AtlasManifest.Suffix);

        [MenuItem("Assets/Asset Atlas/Rebuild Materials and Prefab")]
        static void Rebuild() => Build(AssetDatabase.GetAssetPath(Selection.activeObject));

        /// <summary>Builds every export in the project. For batch mode:
        /// <c>-executeMethod AssetAtlas.Bridge.AtlasBuilder.BuildAll</c>.</summary>
        public static void BuildAll()
        {
            AssetDatabase.Refresh();
            var manifests = AssetDatabase.FindAssets("", new[] { "Assets" })
                .Select(AssetDatabase.GUIDToAssetPath)
                .Where(p => p.EndsWith(AtlasManifest.Suffix))
                .Distinct()
                .ToArray();
            var built = manifests.Count(p => Build(p) != null);
            Debug.Log($"Asset Atlas: built {built} of {manifests.Length} export(s).");
            if (Application.isBatchMode && built < manifests.Length) EditorApplication.Exit(1);
        }

        /// <summary>Returns the prefab's path, or null if the export isn't ready or can't be built.</summary>
        public static string Build(string manifestPath)
        {
            if (!File.Exists(manifestPath)) return null;
            var m = AtlasManifest.Load(manifestPath);
            if (m == null || m.lods == null || m.lods.Length == 0) return null;
            var root = Path.GetDirectoryName(manifestPath).Replace('\\', '/') + "/";

            var lods = m.lods.Select(f => AssetDatabase.LoadAssetAtPath<GameObject>(root + f)).ToArray();
            if (lods.Any(l => l == null))
            {
                Debug.LogWarning($"Asset Atlas: {m.name} has meshes Unity hasn't imported as models yet. GLB import needs the glTFast package (com.unity.cloud.gltfast); FBX imports natively.");
                return null;
            }

            var pipeline = Resolve(m.pipeline);
            var shader = ShaderFor(pipeline);
            if (shader == null)
            {
                Debug.LogError($"Asset Atlas: no {pipeline} Lit shader in this project; {m.name} was not built.");
                return null;
            }

            var matDir = root + "Materials";
            if (!AssetDatabase.IsValidFolder(matDir)) AssetDatabase.CreateFolder(root.TrimEnd('/'), "Materials");
            var materials = (m.materials ?? Array.Empty<AtlasMaterial>())
                .ToDictionary(x => x.name, x => MakeMaterial(x, root, matDir, shader, pipeline));

            var go = new GameObject(m.name);
            try
            {
                if (lods.Length == 1)
                {
                    Attach(lods[0], go.transform, materials);
                }
                else
                {
                    var entries = new LOD[lods.Length];
                    for (var i = 0; i < lods.Length; i++)
                    {
                        var child = new GameObject($"{m.name}_LOD{i}");
                        child.transform.SetParent(go.transform, false);
                        Attach(lods[i], child.transform, materials);
                        // Halve the screen height per level; the last one culls at 1%.
                        var height = i == lods.Length - 1 ? 0.01f : 0.5f / (1 << i);
                        entries[i] = new LOD(height, child.GetComponentsInChildren<Renderer>());
                    }
                    var group = go.AddComponent<LODGroup>();
                    group.SetLODs(entries);
                    group.RecalculateBounds();
                }
                var prefabPath = root + m.name + ".prefab";
                PrefabUtility.SaveAsPrefabAsset(go, prefabPath);
                Debug.Log($"Asset Atlas: built {prefabPath} ({pipeline}, {materials.Count} material(s), {lods.Length} LOD(s)).");
                return prefabPath;
            }
            finally
            {
                Object.DestroyImmediate(go);
            }
        }

        /// <summary>Copies the imported model's hierarchy under <paramref name="parent"/> and gives each
        /// renderer the built material whose slot name matches its imported one.</summary>
        static void Attach(GameObject model, Transform parent, System.Collections.Generic.Dictionary<string, Material> materials)
        {
            var copy = Object.Instantiate(model, parent, false);
            copy.name = model.name;
            foreach (var r in copy.GetComponentsInChildren<Renderer>())
            {
                r.sharedMaterials = r.sharedMaterials
                    .Select(mat => mat != null && materials.TryGetValue(mat.name, out var built) ? built : mat)
                    .ToArray();
            }
        }

        static Pipeline Resolve(string wanted)
        {
            switch (wanted)
            {
                case "hdrp": return Pipeline.Hdrp;
                case "urp": return Pipeline.Urp;
                case "builtin": return Pipeline.Builtin;
            }
            var asset = GraphicsSettings.currentRenderPipeline;
            var type = asset == null ? "" : asset.GetType().Name;
            if (type.Contains("HDRenderPipeline")) return Pipeline.Hdrp;
            if (type.Contains("UniversalRenderPipeline")) return Pipeline.Urp;
            return Pipeline.Builtin;
        }

        static Shader ShaderFor(Pipeline p) => Shader.Find(p switch
        {
            Pipeline.Hdrp => "HDRP/Lit",
            Pipeline.Urp => "Universal Render Pipeline/Lit",
            _ => "Standard",
        });

        static Material MakeMaterial(AtlasMaterial spec, string root, string dir, Shader shader, Pipeline p)
        {
            var path = $"{dir}/{Safe(spec.name)}.mat";
            var mat = AssetDatabase.LoadAssetAtPath<Material>(path);
            if (mat == null)
            {
                mat = new Material(shader) { name = spec.name };
                AssetDatabase.CreateAsset(mat, path);
            }
            else
            {
                mat.shader = shader;
            }
            Texture2D Tex(string f) => string.IsNullOrEmpty(f) ? null : AssetDatabase.LoadAssetAtPath<Texture2D>(root + f);
            var baseColor = Tex(spec.baseColorMap);
            var normal = Tex(spec.normalMap);
            var mask = Tex(spec.maskMap);

            switch (p)
            {
                case Pipeline.Hdrp:
                    mat.SetTexture("_BaseColorMap", baseColor);
                    mat.SetTexture("_NormalMap", normal);
                    mat.SetTexture("_MaskMap", mask);
                    if (mask != null)
                    {
                        mat.SetFloat("_MetallicRemapMin", 0f); mat.SetFloat("_MetallicRemapMax", 1f);
                        mat.SetFloat("_SmoothnessRemapMin", 0f); mat.SetFloat("_SmoothnessRemapMax", 1f);
                        mat.SetFloat("_AORemapMin", 0f); mat.SetFloat("_AORemapMax", 1f);
                    }
                    else
                    {
                        mat.SetFloat("_Metallic", 0f);
                        mat.SetFloat("_Smoothness", 0.5f);
                    }
                    SetKeyword(mat, "_NORMALMAP", normal != null);
                    SetKeyword(mat, "_MASKMAP", mask != null);
                    ValidateHdrp(mat);
                    break;
                case Pipeline.Urp:
                    mat.SetTexture("_BaseMap", baseColor);
                    mat.SetTexture("_BumpMap", normal);
                    // The mask map doubles as URP's metallic (R, smoothness in A) and occlusion (G) maps.
                    mat.SetTexture("_MetallicGlossMap", mask);
                    mat.SetTexture("_OcclusionMap", mask);
                    mat.SetFloat("_Smoothness", mask != null ? 1f : 0.5f);
                    SetKeyword(mat, "_NORMALMAP", normal != null);
                    SetKeyword(mat, "_METALLICSPECGLOSSMAP", mask != null);
                    SetKeyword(mat, "_OCCLUSIONMAP", mask != null);
                    break;
                default:
                    mat.SetTexture("_MainTex", baseColor);
                    mat.SetTexture("_BumpMap", normal);
                    mat.SetTexture("_MetallicGlossMap", mask);
                    mat.SetTexture("_OcclusionMap", mask);
                    SetKeyword(mat, "_NORMALMAP", normal != null);
                    SetKeyword(mat, "_METALLICGLOSSMAP", mask != null);
                    break;
            }
            EditorUtility.SetDirty(mat);
            AssetDatabase.SaveAssetIfDirty(mat);
            return mat;
        }

        static void SetKeyword(Material m, string k, bool on)
        {
            if (on) m.EnableKeyword(k); else m.DisableKeyword(k);
        }

        /// <summary>HDRP derives keywords and passes from the material's properties; it exposes that as
        /// HDMaterial.ValidateMaterial. Called by reflection so this package compiles without HDRP.</summary>
        static void ValidateHdrp(Material m)
        {
            var t = Type.GetType("UnityEngine.Rendering.HighDefinition.HDMaterial, Unity.RenderPipelines.HighDefinition.Runtime");
            var validate = t?.GetMethod("ValidateMaterial", new[] { typeof(Material) });
            validate?.Invoke(null, new object[] { m });
        }

        static string Safe(string name) =>
            string.Concat(name.Select(c => Path.GetInvalidFileNameChars().Contains(c) ? '_' : c));
    }
}
