using System;
using System.Diagnostics;
using System.Threading;
using System.Threading.Tasks;

namespace Flint.Bridge
{
    /// <summary>Creates, configures, and releases a fixed host's Bridge and ExecutionSession.</summary>
    public sealed class BridgeManager : IDisposable
    {
        private readonly object gate = new object();
        private readonly string host;
        private readonly Func<string> runtimeVersion;
        private readonly Func<ExecutionSession> createSession;
        private readonly Action<Action> dispatch;
        private readonly Action onStopped;
        private NativeCore bridge;
        private ExecutionSession session;
        private string library;
        private readonly EventHandler unload;
        private bool disposed;

        public BridgeManager(string host, Func<string> runtimeVersion,
            Func<ExecutionSession> createSession, Action<Action> dispatch, Action onStopped = null)
        {
            this.host = host;
            this.runtimeVersion = runtimeVersion;
            this.createSession = createSession;
            this.dispatch = dispatch;
            this.onStopped = onStopped;
            unload = (_, __) => Dispose();
            AppDomain.CurrentDomain.DomainUnload += unload;
        }

        public bool Connected { get { lock (gate) return bridge != null && bridge.Connected; } }
        public bool Busy { get { lock (gate) return bridge != null && bridge.Busy; } }
        public string StatusJson { get { lock (gate) return bridge?.StatusJson; } }
        public string InstanceId { get { lock (gate) return bridge?.InstanceId; } }
        public string NativeLibrary { get { lock (gate) return library; } }

        public string ResolveRuntime(string kind)
        {
            lock (gate)
            {
                if (bridge == null) throw new InvalidOperationException("No Bridge has been started");
                return bridge.ResolveRuntime(kind);
            }
        }

        public HostSettings Settings
        {
            get
            {
                var status = StatusJson;
                return status == null ? null : Json.Read<BridgeStatus>(status).Settings;
            }
        }

        public void Connect(string nativeLibrary, HostSettings settings)
        {
            lock (gate)
            {
                if (disposed) throw new ObjectDisposedException(nameof(BridgeManager));
                if (bridge != null)
                {
                    bridge.CheckRunning();
                    var current = Json.Read<BridgeStatus>(bridge.StatusJson).Settings;
                    if (current.Address != settings.Address || current.Port != settings.Port ||
                        (current.Token ?? "") != (settings.Token ?? ""))
                        throw new InvalidOperationException("Disconnect the existing Bridge before changing its endpoint or token");
                    return;
                }
                library = nativeLibrary;
                var newSession = createSession();
                NativeCore created;
                try
                {
                    var initialState = newSession.State == ExecutionSessionState.Starting ? "starting" : "ready";
                    created = new NativeCore(library, Json.Write(new BridgeConfiguration
                    {
                        Host = host,
                        RuntimeVersion = string.IsNullOrEmpty(newSession.RuntimeVersion) ? runtimeVersion() : newSession.RuntimeVersion,
                        Settings = settings,
                        InitialSessionState = initialState
                    }), newSession);
                }
                catch { newSession.Dispose(); throw; }
                bridge = created;
                session = newSession;
                created.SetStopCallback(() => HandleRemoteStop(created));
            }
        }

        private void HandleRemoteStop(NativeCore stoppedCore)
        {
            bool released = false;
            lock (gate)
            {
                if (bridge == stoppedCore)
                {
                    Release();
                    released = true;
                }
            }
            if (released) onStopped?.Invoke();
        }

        public void Configure(HostSettings settings, string nativeLibrary = null)
        {
            lock (gate)
            {
                if (bridge == null)
                {
                    var path = nativeLibrary ?? library;
                    if (path == null) throw new InvalidOperationException("Bridge has no native library path");
                    Connect(path, settings);
                    return;
                }
                bridge.ApplySettings(Json.Write(settings));
            }
        }

        /// <summary>Dispatch initialization once; cancellation only prevents work that has not begun.</summary>
        public string Attach(Action initialize, int timeoutMilliseconds = 20000)
        {
            var elapsed = Stopwatch.StartNew();
            // 0 = queued, 1 = started, 2 = cancelled. The dispatch callback can
            // outlive this wait, so it must not reference a disposed wait handle.
            int state = 0;
            var completion = new TaskCompletionSource<bool>();
            try
            {
                dispatch(() =>
                {
                    if (Interlocked.CompareExchange(ref state, 1, 0) != 0) return;
                    try { initialize(); completion.SetResult(true); }
                    catch (Exception error) { completion.SetException(error); }
                });
            }
            catch { Interlocked.CompareExchange(ref state, 2, 0); throw; }
            try
            {
                if (!completion.Task.Wait(Math.Max(0, timeoutMilliseconds - (int)elapsed.ElapsedMilliseconds)))
                {
                    if (Interlocked.CompareExchange(ref state, 2, 0) == 0)
                        throw new TimeoutException("Bridge initialization timed out and was cancelled before starting");
                    throw new TimeoutException("Bridge initialization is still in progress; connection outcome is unknown");
                }
            }
            catch (AggregateException error) { throw error.InnerException; }
            while (!Connected && elapsed.ElapsedMilliseconds < timeoutMilliseconds)
                Thread.Sleep(20);
            if (!Connected) throw new TimeoutException("Bridge registration did not complete");
            return InstanceId;
        }

        public void Reconnect()
        {
            lock (gate)
            {
                if (bridge == null) throw new InvalidOperationException("No Bridge has been started");
                bridge.Reconnect();
            }
        }

        /// <summary>Releases the Bridge once no started host code remains; false means retry later.</summary>
        public bool Disconnect()
        {
            lock (gate)
            {
                if (bridge == null) return true;
                if (!bridge.Stop()) return false;
                Release();
                return true;
            }
        }

        /// <summary>Abandons any in-flight execution, closes the session, and releases the Bridge.</summary>
        public void Detach(string reason = "detached")
        {
            lock (gate)
            {
                if (bridge == null) return;
                bridge.Abandon(reason);
                Release();
            }
        }

        /// <summary>The hosting context is ending: release the Bridge even if host code has not finished.</summary>
        public void Dispose()
        {
            lock (gate)
            {
                if (disposed) return;
                disposed = true;
                AppDomain.CurrentDomain.DomainUnload -= unload;
                if (bridge != null) Release();
            }
        }

        private void Release()
        {
            bridge.Dispose();
            session.Dispose();
            bridge = null;
            session = null;
        }
    }
}
