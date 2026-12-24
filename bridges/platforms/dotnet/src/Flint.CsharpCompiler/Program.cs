using System.Reflection;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;

using var stdin = new StreamReader(Console.OpenStandardInput(), new UTF8Encoding(false), detectEncodingFromByteOrderMarks: true);
var input = await stdin.ReadToEndAsync();
if (string.IsNullOrWhiteSpace(input))
{
    Console.Error.WriteLine("empty compile request");
    return 2;
}

var request = JsonSerializer.Deserialize<CompileRequest>(input, JsonConfig.Options);
if (request is null)
{
    Console.Error.WriteLine("invalid compile request");
    return 2;
}

var parseOptions = CSharpParseOptions.Default
    .WithLanguageVersion(LanguageVersion.CSharp9)
    .WithPreprocessorSymbols(request.Defines ?? Array.Empty<string>());

var syntaxTree = CSharpSyntaxTree.ParseText(
    request.Code ?? string.Empty,
    parseOptions,
    path: string.IsNullOrEmpty(request.Filename) ? "<flint>" : request.Filename);

var references = new List<MetadataReference>();
var seenPaths = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
var seenNames = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
foreach (var path in request.References ?? Array.Empty<string>())
{
    if (string.IsNullOrWhiteSpace(path) || !File.Exists(path) || !seenPaths.Add(path))
    {
        continue;
    }

    try
    {
        var simpleName = AssemblyName.GetAssemblyName(path).Name;
        if (!string.IsNullOrEmpty(simpleName) && !seenNames.Add(simpleName))
        {
            continue;
        }

        references.Add(MetadataReference.CreateFromFile(path));
    }
    catch
    {
        // Skip non-managed or unreadable assemblies.
    }
}

var assemblyName = string.IsNullOrEmpty(request.AssemblyName)
    ? "FlintExecution_" + Guid.NewGuid().ToString("N")
    : request.AssemblyName;

var compilation = CSharpCompilation.Create(
    assemblyName,
    new[] { syntaxTree },
    references,
    new CSharpCompilationOptions(
        OutputKind.ConsoleApplication,
        optimizationLevel: OptimizationLevel.Debug,
        allowUnsafe: true));

using var peStream = new MemoryStream();
var emit = compilation.Emit(peStream);

var diagnostics = emit.Diagnostics
    .Where(d => d.Severity == DiagnosticSeverity.Error)
    .Select(d =>
    {
        var span = d.Location.GetLineSpan();
        return new CompileDiagnostic(
            span.Path,
            span.StartLinePosition.Line + 1,
            span.StartLinePosition.Character + 1,
            d.Id,
            d.GetMessage());
    })
    .ToArray();

var response = emit.Success
    ? new CompileResponse(true, Convert.ToBase64String(peStream.ToArray()), Array.Empty<CompileDiagnostic>())
    : new CompileResponse(false, null, diagnostics);

using var stdout = new StreamWriter(Console.OpenStandardOutput(), new UTF8Encoding(false));
stdout.Write(JsonSerializer.Serialize(response, JsonConfig.Options));
stdout.Flush();
return 0;

internal static class JsonConfig
{
    internal static readonly JsonSerializerOptions Options = new()
    {
        PropertyNamingPolicy = JsonNamingPolicy.CamelCase,
        PropertyNameCaseInsensitive = true,
        DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull,
    };
}

internal sealed record CompileRequest(
    string? Code,
    string? Filename,
    string? AssemblyName,
    string[]? References,
    string[]? Defines);

internal sealed record CompileDiagnostic(string File, int Line, int Column, string Id, string Message);

internal sealed record CompileResponse(bool Ok, string? AssemblyBase64, CompileDiagnostic[] Diagnostics);
