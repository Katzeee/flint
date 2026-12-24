using System;
using System.Collections.Generic;
using System.IO;
using System.Threading;
using System.Threading.Tasks;
using Flint.Bridge;

namespace Flint.Unity
{
    internal sealed class UnityExecution : IExecutor
    {
        private readonly AsyncLocal<object> logScope = new AsyncLocal<object>();
        private readonly Func<string> resolveCompiler;

        internal UnityExecution(Func<string> resolveCompiler)
        {
            this.resolveCompiler = resolveCompiler;
        }

        public Task<object> Prepare(ExecutionRequest request)
        {
            var compilerPath = resolveCompiler();
            var references = CollectReferences();
            var defines = CollectDefines();
            return CompileAsync(compilerPath, request.Code ?? "", request.Filename, references, defines);
        }

        private static async Task<object> CompileAsync(string compilerPath, string code, string filename, string[] references, string[] defines)
        {
            return await CsharpCompiler.CompileAsync(compilerPath, code, filename, references, defines).ConfigureAwait(false);
        }

        public Task Run(object preparedResult, TextWriter stdout, TextWriter stderr)
        {
            var assemblyBytes = (byte[])preparedResult;
            var scope = new object();
            var unsubscribe = ReflectionApi.Subscribe(UnityRuntime.Application, null, "logMessageReceivedThreaded", arguments =>
            {
                if (logScope.Value != scope) return;
                var type = arguments[2].ToString();
                (type == "Error" || type == "Exception" || type == "Assert" ? stderr : stdout).WriteLine((string)arguments[0]);
            });
            try { logScope.Value = scope; ManagedAssembly.InvokeEntryPoint(assemblyBytes); }
            finally { logScope.Value = null; unsubscribe(); }
            return Task.CompletedTask;
        }

        private static string[] CollectReferences()
        {
            var references = new List<string>();
            var seen = new HashSet<string>(StringComparer.OrdinalIgnoreCase);

            foreach (var assembly in AppDomain.CurrentDomain.GetAssemblies())
            {
                if (assembly.IsDynamic) continue;
                try
                {
                    var location = assembly.Location;
                    if (!string.IsNullOrEmpty(location) && File.Exists(location) && seen.Add(location))
                        references.Add(location);
                }
                catch
                {
                    // Skip assemblies without an accessible file location.
                }
            }

            try
            {
                var projectRoot = Path.GetDirectoryName((string)ReflectionApi.Get(UnityRuntime.Application, "dataPath"));
                var editorType = Enum.Parse(UnityRuntime.AssembliesType, "Editor");
                var getAssemblies = UnityRuntime.CompilationPipeline.GetMethod("GetAssemblies", new[] { UnityRuntime.AssembliesType });
                var assemblies = getAssemblies?.Invoke(null, new[] { editorType }) as Array;
                if (assemblies != null)
                {
                    foreach (var item in assemblies)
                    {
                        var outputPath = ReflectionApi.Member(item, "outputPath") as string;
                        if (string.IsNullOrEmpty(outputPath)) continue;
                        var fullPath = Path.IsPathRooted(outputPath) || string.IsNullOrEmpty(projectRoot)
                            ? outputPath
                            : Path.GetFullPath(Path.Combine(projectRoot, outputPath));
                        if (File.Exists(fullPath) && seen.Add(fullPath))
                            references.Add(fullPath);
                    }
                }
            }
            catch
            {
                // AppDomain assemblies already cover loaded engine, editor, and script assemblies.
            }

            return references.ToArray();
        }

        private static string[] CollectDefines()
        {
            var defines = new List<string>();
            var seen = new HashSet<string>(StringComparer.Ordinal);
            if (seen.Add("UNITY_EDITOR")) defines.Add("UNITY_EDITOR");

            try
            {
                var active = ReflectionApi.Get(UnityRuntime.BuildSettings, "activeScriptCompilationDefines") as string[];
                if (active != null)
                {
                    foreach (var define in active)
                    {
                        if (!string.IsNullOrEmpty(define) && seen.Add(define))
                            defines.Add(define);
                    }
                }
            }
            catch
            {
                // Fall back to UNITY_EDITOR alone if active defines cannot be queried.
            }

            return defines.ToArray();
        }
    }
}
