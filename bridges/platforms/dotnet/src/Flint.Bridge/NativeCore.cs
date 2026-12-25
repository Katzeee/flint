using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;

namespace Flint.Bridge
{
    /// <summary>Why no Bridge was created.</summary>
    public enum BridgeCreationErrorKind
    {
        InvalidConfiguration,
        /// <summary>Another Bridge owns this process.</summary>
        Claimed,
        System,
        LibraryUnavailable,
        AbiMismatch
    }

    /// <summary>No Bridge was created; <see cref="Kind"/> names why.</summary>
    public sealed class BridgeCreationException : Exception
    {
        public BridgeCreationException(BridgeCreationErrorKind kind, string message) : base(message)
        {
            Kind = kind;
        }

        public BridgeCreationErrorKind Kind { get; }
    }

    /// <summary>The Bridge refused a settings change while host code is executing.</summary>
    public sealed class BridgeBusyException : InvalidOperationException
    {
        public BridgeBusyException() : base("Bridge is executing host code") { }
    }

    public sealed class BridgeStoppedException : InvalidOperationException
    {
        public BridgeStoppedException() : base("Bridge has stopped; finish disconnect before starting another Bridge") { }
    }

    /// <summary>
    /// Loads the native core and creates it with the host's execution session.
    /// A created core keeps its library loaded so steps the host still holds stay callable.
    /// </summary>
    public sealed class NativeCore : IDisposable
    {
        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern IntPtr LoadLibraryW(string path);

        [DllImport("kernel32.dll", CharSet = CharSet.Ansi, SetLastError = true)]
        private static extern IntPtr GetProcAddress(IntPtr module, string name);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool FreeLibrary(IntPtr module);

        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        private delegate uint AbiVersionFn();
        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        private delegate IntPtr CreateFn(IntPtr config, [In] ref ExecutionBinding executionBinding, out uint errorKind, out IntPtr errorMessage);
        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        [return: MarshalAs(UnmanagedType.I1)]
        private delegate bool StatusFn(IntPtr handle);
        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        private delegate void StopCallbackFn(IntPtr context);
        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        [return: MarshalAs(UnmanagedType.I1)]
        private delegate bool SetStopCallbackFn(IntPtr handle, IntPtr context, StopCallbackFn callback);
        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        private delegate IntPtr InstanceIdFn(IntPtr handle);
        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        private delegate void HandleFn(IntPtr handle);
        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        private delegate uint ApplySettingsFn(IntPtr handle, IntPtr settings);
        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        [return: MarshalAs(UnmanagedType.I1)]
        private delegate bool ReportSessionStateFn(IntPtr handle, uint state, IntPtr code, IntPtr message, IntPtr runtimeVersion);
        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        [return: MarshalAs(UnmanagedType.I1)]
        private delegate bool AbandonFn(IntPtr handle, IntPtr reason);
        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        private delegate IntPtr ResolveRuntimeFn(IntPtr kind, out IntPtr errorMessage);
        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        private delegate void StringFreeFn(IntPtr value);

        private IntPtr _module;
        private IntPtr _handle;
        private readonly CreateFn _create;
        private readonly StatusFn _stop;
        private readonly StatusFn _connected;
        private readonly StatusFn _busy;
        private readonly StatusFn _stopped;
        private readonly SetStopCallbackFn _setStopCallback;
        private readonly InstanceIdFn _instanceId;
        private readonly InstanceIdFn _statusJson;
        private readonly StatusFn _reconnect;
        private readonly ApplySettingsFn _applySettings;
        private readonly ReportSessionStateFn _reportSessionState;
        private readonly AbandonFn _abandon;
        private readonly HandleFn _destroy;
        private readonly ResolveRuntimeFn _resolveRuntime;
        private readonly StringFreeFn _stringFree;
        private readonly ExecutionAdapter _executionAdapter;
        private StopCallbackFn _stopCallbackDelegate;

        public NativeCore(string libraryPath, string configJson, ExecutionSession session)
        {
            if (libraryPath == null) throw new ArgumentNullException(nameof(libraryPath));
            if (configJson == null) throw new ArgumentNullException(nameof(configJson));
            if (session == null) throw new ArgumentNullException(nameof(session));
            _module = LoadLibraryW(libraryPath);
            if (_module == IntPtr.Zero)
            {
                int error = Marshal.GetLastWin32Error();
                throw new BridgeCreationException(BridgeCreationErrorKind.LibraryUnavailable,
                    "Cannot load Bridge core: " + libraryPath + " (" + new Win32Exception(error).Message + ")");
            }
            try
            {
                if (Function<AbiVersionFn>("flint_bridge_abi_version")() != 3)
                    throw new BridgeCreationException(BridgeCreationErrorKind.AbiMismatch, "Unsupported native Bridge ABI");
                _create = Function<CreateFn>("flint_bridge_create");
                _stop = Function<StatusFn>("flint_bridge_stop");
                _connected = Function<StatusFn>("flint_bridge_connected");
                _busy = Function<StatusFn>("flint_bridge_busy");
                _stopped = Function<StatusFn>("flint_bridge_stopped");
                _setStopCallback = Function<SetStopCallbackFn>("flint_bridge_set_stop_callback");
                _instanceId = Function<InstanceIdFn>("flint_bridge_instance_id");
                _statusJson = Function<InstanceIdFn>("flint_bridge_status_json");
                _reconnect = Function<StatusFn>("flint_bridge_reconnect");
                _applySettings = Function<ApplySettingsFn>("flint_bridge_apply_settings");
                _reportSessionState = Function<ReportSessionStateFn>("flint_bridge_report_session_state");
                _abandon = Function<AbandonFn>("flint_bridge_abandon");
                _destroy = Function<HandleFn>("flint_bridge_destroy");
                _resolveRuntime = Function<ResolveRuntimeFn>("flint_bridge_resolve_runtime");
                _stringFree = Function<StringFreeFn>("flint_bridge_string_free");
                _executionAdapter = new ExecutionAdapter(this, session);
                var executionBinding = _executionAdapter.ExecutionBinding;
                IntPtr config = Utf8(configJson);
                uint errorKind;
                IntPtr errorMessage;
                try { _handle = _create(config, ref executionBinding, out errorKind, out errorMessage); }
                finally { Marshal.FreeHGlobal(config); }
                string message = TakeString(errorMessage);
                if (_handle == IntPtr.Zero)
                    throw new BridgeCreationException(CreationErrorKind(errorKind), message ?? "Cannot start native Bridge core");
                _executionAdapter.AttachCore(this);
            }
            catch
            {
                FreeLibrary(_module);
                _module = IntPtr.Zero;
                throw;
            }
        }

        // Creation error codes from the native core.
        private static BridgeCreationErrorKind CreationErrorKind(uint code)
        {
            switch (code)
            {
                case 1: return BridgeCreationErrorKind.InvalidConfiguration;
                case 2: return BridgeCreationErrorKind.Claimed;
                default: return BridgeCreationErrorKind.System;
            }
        }

        internal T Function<T>(string name) where T : class
        {
            IntPtr address = GetProcAddress(_module, name);
            if (address == IntPtr.Zero)
                throw new BridgeCreationException(BridgeCreationErrorKind.AbiMismatch, "Bridge core is missing " + name);
            return (T)(object)Marshal.GetDelegateForFunctionPointer(address, typeof(T));
        }

        internal static IntPtr Utf8(string value)
        {
            if (value == null) return IntPtr.Zero;
            byte[] bytes = Encoding.UTF8.GetBytes(value + "\0");
            IntPtr buffer = Marshal.AllocHGlobal(bytes.Length);
            Marshal.Copy(bytes, 0, buffer, bytes.Length);
            return buffer;
        }

        internal static string ReadUtf8(IntPtr value)
        {
            if (value == IntPtr.Zero) return null;
            int length = 0;
            while (Marshal.ReadByte(value, length) != 0) length++;
            byte[] bytes = new byte[length];
            Marshal.Copy(value, bytes, 0, length);
            return Encoding.UTF8.GetString(bytes);
        }
        internal string TakeString(IntPtr value)
        {
            try { return ReadUtf8(value); }
            finally { if (value != IntPtr.Zero) _stringFree(value); }
        }

        internal IntPtr Handle
        {
            get
            {
                if (_handle == IntPtr.Zero) throw new ObjectDisposedException(nameof(NativeCore));
                return _handle;
            }
        }

        public bool Connected { get { return _connected(Handle); } }
        public bool Busy { get { return _busy(Handle); } }
        public bool Stopped { get { return _handle == IntPtr.Zero || _stopped(_handle); } }
        public string InstanceId { get { return TakeString(_instanceId(Handle)); } }
        public string StatusJson { get { return TakeString(_statusJson(Handle)); } }

        public void SetStopCallback(Action callback)
        {
            if (callback == null)
            {
                if (_handle != IntPtr.Zero) _setStopCallback(_handle, IntPtr.Zero, null);
                _stopCallbackDelegate = null;
                return;
            }
            StopCallbackFn fn = _ => callback();
            _stopCallbackDelegate = fn;
            if (_handle == IntPtr.Zero || !_setStopCallback(_handle, IntPtr.Zero, fn))
            {
                _stopCallbackDelegate = null;
                callback();
            }
        }

        public bool ReportSessionState(ExecutionSessionState state, string code = null, string message = null, string runtimeVersion = null)
        {
            if (_handle == IntPtr.Zero) return false;
            IntPtr c = Utf8(code);
            IntPtr m = Utf8(message);
            IntPtr rv = Utf8(runtimeVersion);
            try { return _reportSessionState(_handle, (uint)state, c, m, rv); }
            finally
            {
                if (c != IntPtr.Zero) Marshal.FreeHGlobal(c);
                if (m != IntPtr.Zero) Marshal.FreeHGlobal(m);
                if (rv != IntPtr.Zero) Marshal.FreeHGlobal(rv);
            }
        }

        public bool Abandon(string reason = null)
        {
            if (_handle == IntPtr.Zero) return false;
            IntPtr r = Utf8(reason);
            try { return _abandon(_handle, r); }
            finally { if (r != IntPtr.Zero) Marshal.FreeHGlobal(r); }
        }

        /// <summary>Ends the connection; false while started host code is still active.</summary>
        public bool Stop() { return _handle == IntPtr.Zero || _stop(_handle); }

        public void Reconnect() { if (!_reconnect(Handle)) throw new BridgeStoppedException(); }
        public void CheckRunning() { if (Stopped) throw new BridgeStoppedException(); }
        public void ApplySettings(string settingsJson)
        {
            if (settingsJson == null) throw new ArgumentNullException(nameof(settingsJson));
            IntPtr settings = Utf8(settingsJson);
            try
            {
                uint result = _applySettings(Handle, settings);
                if (result == 1) throw new BridgeBusyException();
                if (result == 2) throw new ArgumentException("Invalid Bridge connection settings", nameof(settingsJson));
                if (result == 3) throw new BridgeStoppedException();
            }
            finally { Marshal.FreeHGlobal(settings); }
        }

        public string ResolveRuntime(string kind)
        {
            if (string.IsNullOrEmpty(kind)) throw new ArgumentNullException(nameof(kind));
            IntPtr name = Utf8(kind);
            IntPtr errorMessage;
            IntPtr resolved;
            try { resolved = _resolveRuntime(name, out errorMessage); }
            finally { Marshal.FreeHGlobal(name); }
            string error = TakeString(errorMessage);
            string path = TakeString(resolved);
            if (string.IsNullOrEmpty(path))
                throw new InvalidOperationException(error ?? ("Managed runtime unavailable: " + kind));
            return path;
        }

        /// <summary>Destroys the core; call after Stop returns true unless the hosting context is ending.</summary>
        public void Dispose()
        {
            _executionAdapter.DetachCore();
            if (_handle != IntPtr.Zero)
            {
                _destroy(_handle);
                _handle = IntPtr.Zero;
            }
            _stopCallbackDelegate = null;
        }
    }
}
