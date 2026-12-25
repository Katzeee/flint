using System.IO;
using System.Runtime.Serialization;
using System.Runtime.Serialization.Json;
using System.Text;

namespace Flint.Bridge
{
    [DataContract]
    public class HostSettings
    {
        [DataMember(Name = "address")] public string Address { get; set; }
        // Null is omitted: the core uses this machine's Bridge port.
        [DataMember(Name = "port", EmitDefaultValue = false)] public int? Port { get; set; }
        [DataMember(Name = "name")] public string Name { get; set; }
        // Null is omitted: the core reads an absent or empty token as this machine's token.
        [DataMember(Name = "token", EmitDefaultValue = false)] public string Token { get; set; }
    }

    [DataContract]
    internal sealed class BridgeConfiguration
    {
        [DataMember(Name = "host")] public string Host { get; set; }
        [DataMember(Name = "settings")] public HostSettings Settings { get; set; }
        [DataMember(Name = "runtime_version")] public string RuntimeVersion { get; set; }
        [DataMember(Name = "initial_session_state", EmitDefaultValue = false)] public string InitialSessionState { get; set; }
    }

    [DataContract]
    internal sealed class BridgeStatus
    {
        [DataMember(Name = "settings")] public HostSettings Settings { get; set; }
    }

    [DataContract]
    public sealed class ExecutionRequest
    {
        [DataMember(Name = "code")] public string Code { get; set; }
        [DataMember(Name = "filename")] public string Filename { get; set; }
    }

    internal static class Json
    {
        public static string Write<T>(T value)
        {
            using (var stream = new MemoryStream())
            {
                new DataContractJsonSerializer(typeof(T)).WriteObject(stream, value);
                return Encoding.UTF8.GetString(stream.ToArray());
            }
        }

        public static T Read<T>(string value)
        {
            using (var stream = new MemoryStream(Encoding.UTF8.GetBytes(value)))
                return (T)new DataContractJsonSerializer(typeof(T)).ReadObject(stream);
        }
    }
}
