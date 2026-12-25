using System;
using System.Collections.Generic;
using System.IO;
using System.Threading.Tasks;

namespace Flint.Bridge
{
    /// <summary>
    /// Prepare turns a request into the value Run executes. Either Task may complete
    /// later. A prepared result that is IDisposable is disposed after Run completes or
    /// when the Bridge stops before running it.
    /// </summary>
    public interface IExecutor
    {
        Task<object> Prepare(ExecutionRequest request);
        Task Run(object preparedResult, TextWriter stdout, TextWriter stderr);
    }

    /// <summary>Runs callbacks on the host's execution thread; disposed after the Bridge is released.</summary>
    public interface IExecutionScheduler : IDisposable
    {
        void Post(Action callback);
    }

    public enum ExecutionSessionState : uint
    {
        Starting = 0,
        Ready = 1,
        Busy = 2,
        Lost = 3,
        Closed = 4
    }

    /// <summary>Live binding through which a Bridge prepares and executes code in a host runtime.</summary>
    public class ExecutionSession : IDisposable
    {
        private readonly object gate = new object();
        private readonly List<Action<string, string>> lostListeners = new List<Action<string, string>>();
        private readonly List<Action<string>> readyListeners = new List<Action<string>>();
        private ExecutionSessionState state;
        private string runtimeVersion;
        private string lostCode;
        private string lostMessage;

        public IExecutor Executor { get; }
        public IExecutionScheduler Scheduler { get; }

        public string RuntimeVersion
        {
            get { lock (gate) return runtimeVersion; }
        }

        public ExecutionSessionState State
        {
            get { lock (gate) return state; }
        }

        public ExecutionSession(
            IExecutor executor,
            IExecutionScheduler scheduler,
            string runtimeVersion = null,
            ExecutionSessionState initialState = ExecutionSessionState.Ready)
        {
            if (initialState != ExecutionSessionState.Starting && initialState != ExecutionSessionState.Ready)
                throw new ArgumentOutOfRangeException(nameof(initialState));
            Executor = executor ?? throw new ArgumentNullException(nameof(executor));
            Scheduler = scheduler ?? throw new ArgumentNullException(nameof(scheduler));
            this.runtimeVersion = runtimeVersion;
            this.state = initialState;
        }

        public virtual Task<object> Prepare(ExecutionRequest request)
        {
            return Executor.Prepare(request);
        }

        public virtual Task Submit(object preparedResult, TextWriter stdout, TextWriter stderr)
        {
            return Executor.Run(preparedResult, stdout, stderr);
        }

        public Action OnLost(Action<string, string> callback)
        {
            if (callback == null) throw new ArgumentNullException(nameof(callback));
            bool fireNow = false;
            string code = null;
            string message = null;
            lock (gate)
            {
                if (state == ExecutionSessionState.Lost)
                {
                    fireNow = true;
                    code = lostCode ?? "host_session_lost";
                    message = lostMessage ?? "host execution session was lost";
                }
                else if (state != ExecutionSessionState.Closed)
                {
                    lostListeners.Add(callback);
                }
            }
            if (fireNow) callback(code, message);
            return () => { lock (gate) lostListeners.Remove(callback); };
        }

        public Action OnReady(Action<string> callback)
        {
            if (callback == null) throw new ArgumentNullException(nameof(callback));
            lock (gate)
            {
                if (state == ExecutionSessionState.Starting)
                    readyListeners.Add(callback);
            }
            return () => { lock (gate) readyListeners.Remove(callback); };
        }

        protected bool MarkReady(string newRuntimeVersion = null)
        {
            List<Action<string>> listeners = null;
            string version;
            lock (gate)
            {
                if (state == ExecutionSessionState.Lost || state == ExecutionSessionState.Closed)
                    return false;
                if (!string.IsNullOrEmpty(newRuntimeVersion))
                    runtimeVersion = newRuntimeVersion;
                if (state == ExecutionSessionState.Starting)
                {
                    listeners = new List<Action<string>>(readyListeners);
                    readyListeners.Clear();
                }
                state = ExecutionSessionState.Ready;
                version = runtimeVersion;
            }
            if (listeners != null)
            {
                foreach (var listener in listeners) listener(version);
            }
            return true;
        }

        protected bool MarkLost(string code, string message)
        {
            List<Action<string, string>> listeners;
            lock (gate)
            {
                if (state == ExecutionSessionState.Lost || state == ExecutionSessionState.Closed)
                    return false;
                state = ExecutionSessionState.Lost;
                lostCode = code;
                lostMessage = message;
                listeners = new List<Action<string, string>>(lostListeners);
                lostListeners.Clear();
                readyListeners.Clear();
            }
            foreach (var listener in listeners) listener(code, message);
            return true;
        }

        public virtual void Dispose()
        {
            bool shouldClose = false;
            lock (gate)
            {
                if (state != ExecutionSessionState.Closed)
                {
                    state = ExecutionSessionState.Closed;
                    lostListeners.Clear();
                    readyListeners.Clear();
                    shouldClose = true;
                }
            }
            if (shouldClose) Scheduler.Dispose();
        }
    }
}
