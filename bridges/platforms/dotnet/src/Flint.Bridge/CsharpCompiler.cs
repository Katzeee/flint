using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Runtime.Serialization;
using System.Text;
using System.Threading.Tasks;

namespace Flint.Bridge
{
    /// <summary>Compiles standard C# source out of process into a ConsoleApplication PE assembly.</summary>
    public static class CsharpCompiler
    {
        private const string ExecutableName = "flint-csharp-compiler.exe";

        [DataContract]
        private sealed class CompileRequest
        {
            [DataMember(Name = "code")] public string Code { get; set; }
            [DataMember(Name = "filename")] public string Filename { get; set; }
            [DataMember(Name = "assemblyName")] public string AssemblyName { get; set; }
            [DataMember(Name = "references")] public string[] References { get; set; }
            [DataMember(Name = "defines")] public string[] Defines { get; set; }
        }

        [DataContract]
        private sealed class CompileDiagnostic
        {
            [DataMember(Name = "file")] public string File { get; set; }
            [DataMember(Name = "line")] public int Line { get; set; }
            [DataMember(Name = "column")] public int Column { get; set; }
            [DataMember(Name = "id")] public string Id { get; set; }
            [DataMember(Name = "message")] public string Message { get; set; }
        }

        [DataContract]
        private sealed class CompileResponse
        {
            [DataMember(Name = "ok")] public bool Ok { get; set; }
            [DataMember(Name = "assemblyBase64")] public string AssemblyBase64 { get; set; }
            [DataMember(Name = "diagnostics")] public CompileDiagnostic[] Diagnostics { get; set; }
        }

        [DataContract]
        private sealed class RuntimeEndpointsFile
        {
            [DataMember(Name = "tool_dir")] public string ToolDir { get; set; }
        }

        public static Task<byte[]> CompileAsync(string code, string filename, string[] references, string[] defines)
        {
            return Task.Run(() => Compile(code, filename, references, defines));
        }

        public static byte[] Compile(string code, string filename, string[] references, string[] defines)
        {
            var compilerPath = ResolveCompilerPath();
            var request = new CompileRequest
            {
                Code = code ?? "",
                Filename = filename,
                AssemblyName = "FlintExecution_" + Guid.NewGuid().ToString("N"),
                References = references ?? new string[0],
                Defines = defines ?? new string[0],
            };
            var payload = Json.Write(request);
            var startInfo = new ProcessStartInfo(compilerPath)
            {
                UseShellExecute = false,
                CreateNoWindow = true,
                RedirectStandardInput = true,
                RedirectStandardOutput = true,
                RedirectStandardError = true,
                StandardOutputEncoding = Encoding.UTF8,
                StandardErrorEncoding = Encoding.UTF8,
            };

            string stdout;
            string stderr;
            int exitCode;
            using (var process = Process.Start(startInfo))
            {
                if (process == null)
                    throw new InvalidOperationException("Failed to start C# compiler: " + compilerPath);
                var stdoutTask = process.StandardOutput.ReadToEndAsync();
                var stderrTask = process.StandardError.ReadToEndAsync();
                var payloadBytes = Encoding.UTF8.GetBytes(payload);
                process.StandardInput.BaseStream.Write(payloadBytes, 0, payloadBytes.Length);
                process.StandardInput.BaseStream.Flush();
                process.StandardInput.Close();
                stdout = stdoutTask.GetAwaiter().GetResult();
                stderr = stderrTask.GetAwaiter().GetResult();
                process.WaitForExit();
                exitCode = process.ExitCode;
            }

            if (exitCode != 0)
            {
                var detail = string.IsNullOrWhiteSpace(stderr) ? stdout : stderr;
                throw new InvalidOperationException("C# compiler failed (exit " + exitCode + "): " + detail.Trim());
            }

            if (string.IsNullOrWhiteSpace(stdout))
                throw new InvalidOperationException("C# compiler returned no output");

            var response = Json.Read<CompileResponse>(stdout);
            if (!response.Ok)
            {
                var errors = new StringBuilder();
                foreach (var diagnostic in response.Diagnostics ?? new CompileDiagnostic[0])
                {
                    errors.AppendLine(
                        diagnostic.File + "(" + diagnostic.Line + "," + diagnostic.Column + "): error " +
                        diagnostic.Id + ": " + diagnostic.Message);
                }
                throw new InvalidOperationException(errors.Length > 0 ? errors.ToString().TrimEnd() : "C# compilation failed");
            }

            if (string.IsNullOrEmpty(response.AssemblyBase64))
                throw new InvalidOperationException("C# compiler succeeded without returning assembly bytes");

            return Convert.FromBase64String(response.AssemblyBase64);
        }

        private static string ResolveCompilerPath()
        {
            var explicitPath = Environment.GetEnvironmentVariable("FLINT_CSHARP_COMPILER");
            if (!string.IsNullOrWhiteSpace(explicitPath))
            {
                if (File.Exists(explicitPath)) return explicitPath;
                throw new InvalidOperationException("FLINT_CSHARP_COMPILER does not exist: " + explicitPath);
            }

            var searched = new List<string>();
            foreach (var stateDir in StateDirectories())
            {
                var toolDir = ReadToolDir(stateDir);
                if (!string.IsNullOrWhiteSpace(toolDir))
                {
                    var sibling = Path.Combine(toolDir, "runtimes", "csharp-compiler", ExecutableName);
                    searched.Add(sibling);
                    if (File.Exists(sibling)) return sibling;
                }

                var managed = Path.Combine(stateDir, "runtimes", "csharp-compiler", ExecutableName);
                searched.Add(managed);
                if (File.Exists(managed)) return managed;
            }

            var pathVar = Environment.GetEnvironmentVariable("PATH");
            if (!string.IsNullOrEmpty(pathVar))
            {
                foreach (var dir in pathVar.Split(Path.PathSeparator))
                {
                    if (string.IsNullOrWhiteSpace(dir)) continue;
                    var candidate = Path.Combine(dir.Trim(), ExecutableName);
                    if (File.Exists(candidate)) return candidate;
                }
            }

            throw new InvalidOperationException(
                "Flint C# compiler (" + ExecutableName + ") was not found. " +
                "Place it under runtimes/csharp-compiler next to flint.exe or in Flint's local data directory, " +
                "or set FLINT_CSHARP_COMPILER. Checked: " + string.Join(", ", searched.ToArray()));
        }

        private static IEnumerable<string> StateDirectories()
        {
            var testRoot = Environment.GetEnvironmentVariable("FLINT_TEST_ROOT");
            if (!string.IsNullOrWhiteSpace(testRoot)) yield return testRoot;

            var localAppData = Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);
            if (!string.IsNullOrWhiteSpace(localAppData))
                yield return Path.Combine(localAppData, "flint");
        }

        private static string ReadToolDir(string stateDir)
        {
            var endpointsPath = Path.Combine(stateDir, "runtime", "endpoints.json");
            if (!File.Exists(endpointsPath)) return null;
            try
            {
                return Json.Read<RuntimeEndpointsFile>(File.ReadAllText(endpointsPath, Encoding.UTF8))?.ToolDir;
            }
            catch
            {
                return null;
            }
        }
    }
}
