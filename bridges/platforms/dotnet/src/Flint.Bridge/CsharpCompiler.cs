using System;
using System.Diagnostics;
using System.Text;
using System.Threading.Tasks;

namespace Flint.Bridge
{
    /// <summary>Compiles standard C# source out of process into a ConsoleApplication PE assembly.</summary>
    public static class CsharpCompiler
    {
        public static Task<byte[]> CompileAsync(string compilerPath, string code, string filename, string[] references, string[] defines)
        {
            return Task.Run(() => Compile(compilerPath, code, filename, references, defines));
        }

        public static byte[] Compile(string compilerPath, string code, string filename, string[] references, string[] defines)
        {
            var payload = CsharpCompilerJson.WriteUtf8(new CsharpCompileRequest
            {
                Code = code ?? "",
                Filename = filename,
                AssemblyName = "FlintExecution_" + Guid.NewGuid().ToString("N"),
                References = references ?? new string[0],
                Defines = defines ?? new string[0],
            });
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
                process.StandardInput.BaseStream.Write(payload, 0, payload.Length);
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

            var response = CsharpCompilerJson.ReadUtf8<CsharpCompileResponse>(stdout);
            if (!response.Ok)
            {
                var errors = new StringBuilder();
                foreach (var diagnostic in response.Diagnostics ?? new CsharpCompileDiagnostic[0])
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
    }
}
