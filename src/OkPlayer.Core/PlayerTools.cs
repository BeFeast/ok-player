using System;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Runtime.Versioning;
using Microsoft.Win32.SafeHandles;

namespace OkPlayer.Core;

/// <summary>The console programs that work for the player, such as yt-dlp, which may hold the viewer's YouTube sign-in. Windows
/// ends all of them, and what they have started, as soon as the player is gone, however it ends: no thread of the player has to
/// do it. Elsewhere this does nothing.</summary>
public static partial class PlayerTools
{
    // Never closed: Windows does that with the process, and then ends what is in it.
    private static readonly Lazy<SafeFileHandle?> Job = new(() => OperatingSystem.IsWindows() ? Create() : null);

    /// <summary>End all of them now. For the close of the player.</summary>
    public static void EndAll()
    {
        if (OperatingSystem.IsWindows() && Job is { IsValueCreated: true, Value: { } job })
            TerminateJobObject(job, 1);
    }

    /// <summary>Call it as soon as the program has started. When Windows refuses, it runs as it would without this.</summary>
    internal static void Join(Process process)
    {
        if (!OperatingSystem.IsWindows() || Job.Value is not { } job)
            return;
        try { AssignProcessToJobObject(job, process.SafeHandle); }
        catch (InvalidOperationException) { /* it has ended */ }
    }

    [SupportedOSPlatform("windows")]
    private static SafeFileHandle? Create()
    {
        SafeFileHandle job = CreateJobObject(0, 0);
        var limits = new ExtendedLimits { Basic = { LimitFlags = KillOnClose } };
        if (!job.IsInvalid && SetInformationJobObject(job, ExtendedLimitInformation, limits, Marshal.SizeOf<ExtendedLimits>()))
            return job;
        job.Dispose();
        return null;
    }

    private const uint KillOnClose = 0x2000;
    private const int ExtendedLimitInformation = 9;

    [StructLayout(LayoutKind.Sequential)]
    private struct BasicLimits
    {
        public long PerProcessUserTimeLimit, PerJobUserTimeLimit;
        public uint LimitFlags;
        public nuint MinimumWorkingSetSize, MaximumWorkingSetSize;
        public uint ActiveProcessLimit;
        public nuint Affinity;
        public uint PriorityClass, SchedulingClass;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct ExtendedLimits
    {
        public BasicLimits Basic;
        public ulong ReadOperations, WriteOperations, OtherOperations, ReadTransfers, WriteTransfers, OtherTransfers;
        public nuint ProcessMemoryLimit, JobMemoryLimit, PeakProcessMemoryUsed, PeakJobMemoryUsed;
    }

    [LibraryImport("kernel32.dll", EntryPoint = "CreateJobObjectW")]
    private static partial SafeFileHandle CreateJobObject(nint attributes, nint name);

    [LibraryImport("kernel32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static partial bool SetInformationJobObject(SafeFileHandle job, int kind, in ExtendedLimits limits, int size);

    [LibraryImport("kernel32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static partial bool AssignProcessToJobObject(SafeFileHandle job, SafeProcessHandle process);

    [LibraryImport("kernel32.dll")]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static partial bool TerminateJobObject(SafeFileHandle job, uint code);
}
