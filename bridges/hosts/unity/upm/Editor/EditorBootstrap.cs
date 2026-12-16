using System.IO;
using Flint.Bridge;
using UnityEditor;
using UnityEngine;

namespace Flint.Unity
{
    [InitializeOnLoad]
    internal static class EditorBootstrap
    {
        static EditorBootstrap()
        {
            if (AssetDatabase.IsAssetImportWorkerProcess()) return;
            EditorApplication.delayCall += () =>
            {
                try { Start(); }
                catch (BridgeCreationException error)
                {
                    // The settings page stays available so the user can start it with Connect.
                    Debug.LogWarning("Flint Bridge did not start: " + error.Message);
                }
            };
        }

        internal static void Connect()
        {
            WithSettings((library, settings) =>
                EditorBridge.Connect(library, settings.address, settings.EffectivePort, settings.name, settings.token));
        }

        private static void Start()
        {
            WithSettings((library, settings) =>
                EditorBridge.Start(library, settings.address, settings.EffectivePort, settings.name, settings.token));
        }

        private static void WithSettings(System.Action<string, EditorConnectionSettings.Values> action)
        {
            var library = NativeLibrary();
            if (library == null) return;
            action(library, EditorConnectionSettings.Read());
        }

        private static string NativeLibrary()
        {
            var package = UnityEditor.PackageManager.PackageInfo.FindForAssembly(typeof(EditorBootstrap).Assembly);
            return package == null ? null : Path.Combine(package.resolvedPath, "Editor", "Plugins", "flint_bridge_core.dll");
        }
    }
}
