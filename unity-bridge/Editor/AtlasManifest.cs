using System;
using System.IO;
using UnityEngine;

namespace AssetAtlas.Bridge
{
    /// <summary>What Asset Atlas writes next to an exported mesh, as <c>&lt;Mesh&gt;.atlas.json</c>.
    /// Paths are relative to the folder holding the file and use '/'. Empty strings mean "none".</summary>
    [Serializable]
    public class AtlasManifest
    {
        public string format;
        public int version;
        public string name;
        /// <summary>"hdrp", "urp", "builtin", or "auto" to follow the project's active pipeline.</summary>
        public string pipeline;
        /// <summary>One file per LOD, LOD0 first.</summary>
        public string[] lods;
        public AtlasMaterial[] materials;
        public AtlasTexture[] textures;
        public AtlasSource source;

        public const string Suffix = ".atlas.json";

        public static AtlasManifest Load(string assetPath)
        {
            var m = JsonUtility.FromJson<AtlasManifest>(File.ReadAllText(assetPath));
            return m != null && m.format == "asset-atlas-unity" ? m : null;
        }
    }

    [Serializable]
    public class AtlasMaterial
    {
        /// <summary>The mesh's material slot name, as in the GLB.</summary>
        public string name;
        public string baseColorMap;
        /// <summary>Already converted to OpenGL convention (green up).</summary>
        public string normalMap;
        /// <summary>HDRP mask map: R metallic, G occlusion, B detail mask, A smoothness.</summary>
        public string maskMap;
    }

    [Serializable]
    public class AtlasTexture
    {
        public string file;
        /// <summary>"color", "normal" or "mask".</summary>
        public string kind;
    }

    [Serializable]
    public class AtlasSource
    {
        public string pack;
        public string package;
        public string artifact;
        public string build;
    }
}
