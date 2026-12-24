using System;
using System.Reflection;

namespace Flint.Bridge
{
    public static class ManagedAssembly
    {
        public static void InvokeEntryPoint(byte[] assemblyBytes)
        {
            try
            {
                var assembly = Assembly.Load(assemblyBytes);
                var entryPoint = assembly.EntryPoint;
                if (entryPoint == null)
                    throw new InvalidOperationException("Compiled assembly has no entry point");
                var args = entryPoint.GetParameters().Length == 0 ? null : new object[] { new string[0] };
                entryPoint.Invoke(null, args);
            }
            catch (TargetInvocationException error) when (error.InnerException != null)
            {
                System.Runtime.ExceptionServices.ExceptionDispatchInfo.Capture(error.InnerException).Throw();
                throw;
            }
        }
    }
}
