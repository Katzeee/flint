using System.Reflection;
using System.Text;
using Flint.Bridge;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;

using var stdin = new StreamReader(Console.OpenStandardInput(), new UTF8Encoding(false), detectEncodingFromByteOrderMarks: true);
var input = await stdin.ReadToEndAsync();
if (string.IsNullOrWhiteSpace(input))
{
    Console.Error.WriteLine("empty compile request");
    return 2;
}

var request = CsharpCompilerJson.ReadUtf8<CsharpCompileRequest>(input);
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
        return new CsharpCompileDiagnostic
        {
            File = span.Path,
            Line = span.StartLinePosition.Line + 1,
            Column = span.StartLinePosition.Character + 1,
            Id = d.Id,
            Message = d.GetMessage(),
        };
    })
    .ToArray();

var response = new CsharpCompileResponse
{
    Ok = emit.Success,
    AssemblyBase64 = emit.Success ? Convert.ToBase64String(peStream.ToArray()) : null,
    Diagnostics = emit.Success ? Array.Empty<CsharpCompileDiagnostic>() : diagnostics,
};

var output = CsharpCompilerJson.WriteUtf8(response);
using var stdout = Console.OpenStandardOutput();
stdout.Write(output, 0, output.Length);
stdout.Flush();
return 0;
