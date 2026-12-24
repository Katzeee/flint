using System.IO;
using System.Runtime.Serialization;
using System.Runtime.Serialization.Json;
using System.Text;

namespace Flint.Bridge
{
    [DataContract]
    internal sealed class CsharpCompileRequest
    {
        [DataMember(Name = "code")] public string Code { get; set; }
        [DataMember(Name = "filename")] public string Filename { get; set; }
        [DataMember(Name = "assemblyName")] public string AssemblyName { get; set; }
        [DataMember(Name = "references")] public string[] References { get; set; }
        [DataMember(Name = "defines")] public string[] Defines { get; set; }
    }

    [DataContract]
    internal sealed class CsharpCompileDiagnostic
    {
        [DataMember(Name = "file")] public string File { get; set; }
        [DataMember(Name = "line")] public int Line { get; set; }
        [DataMember(Name = "column")] public int Column { get; set; }
        [DataMember(Name = "id")] public string Id { get; set; }
        [DataMember(Name = "message")] public string Message { get; set; }
    }

    [DataContract]
    internal sealed class CsharpCompileResponse
    {
        [DataMember(Name = "ok")] public bool Ok { get; set; }
        [DataMember(Name = "assemblyBase64")] public string AssemblyBase64 { get; set; }
        [DataMember(Name = "diagnostics")] public CsharpCompileDiagnostic[] Diagnostics { get; set; }
    }

    internal static class CsharpCompilerJson
    {
        public static byte[] WriteUtf8<T>(T value)
        {
            using (var stream = new MemoryStream())
            {
                new DataContractJsonSerializer(typeof(T)).WriteObject(stream, value);
                return stream.ToArray();
            }
        }

        public static T ReadUtf8<T>(string text)
        {
            using (var stream = new MemoryStream(Encoding.UTF8.GetBytes(text)))
                return (T)new DataContractJsonSerializer(typeof(T)).ReadObject(stream);
        }
    }
}
