using System.Runtime.InteropServices;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core;

internal enum ClockAction : byte { Query, Seek, Reply, Sample, Diagnostic, End, Drag }

[StructLayout(LayoutKind.Sequential)]
internal struct ClockEvent
{
    public ulong Millis, Id;
    public double Position, Duration;
    public long Read, Size;
    public ClockAction Kind;
    public byte Opening, Accepted, Seeking, Eof, Restart, Paused, Dragging;
}

[StructLayout(LayoutKind.Sequential)]
internal struct ClockReply
{
    public double Played, Leaving;
    public byte Pending, Show, Ended, Rejected, Resume;
}

/// <summary>One open reader. Forward events in UI order to the shared playback clock.</summary>
public sealed class SeekPlace : IDisposable
{
    private readonly TimeProvider _clock;
    private readonly long _opened;
    private readonly PlayheadHandle? _handle;
    private ClockReply _last;

    public unsafe SeekPlace(string location, TimeProvider? clock = null)
    {
        _clock = clock ?? TimeProvider.System;
        _opened = _clock.GetTimestamp();
        if (OkpCore.TryLoad(out _))
        {
            fixed (byte* source = System.Text.Encoding.UTF8.GetBytes(location + "\0"))
                try { _handle = NativeMethods.okp_playhead_new(source); }
                catch (EntryPointNotFoundException) { } // older library
        }
    }

    public void Dispose() => _handle?.Dispose();

    private static byte Flag(bool value) => (byte)(value ? 1 : 0);

    private unsafe ClockReply Send(ClockEvent input, byte[]? message = null)
    {
        if (_handle is null || _handle.IsInvalid)
        {
            // Without the core only mirror the engine. Never persist a speculative target.
            if (input.Kind == ClockAction.Sample && input.Seeking == 0 && input.Eof == 0)
                return _last = new() { Played = input.Position, Leaving = input.Position, Show = 1 };
            return new() { Leaving = _last.Played, Ended = Flag(input.Kind == ClockAction.End) };
        }
        input.Millis = (ulong)_clock.GetElapsedTime(_opened).TotalMilliseconds;
        fixed (byte* text = message)
            return _last = NativeMethods.okp_playhead_event(_handle, input, text);
    }

    public double Played => _last.Played;
    public double Leaving => Send(new()).Leaving;
    public double? Settled => _last.Pending == 0 ? _last.Leaving : null;

    public void Asked(ulong id, double target, bool resume = false, bool repeat = false) =>
        Send(new() { Kind = ClockAction.Seek, Id = id, Position = target, Opening = Flag(resume || repeat) });

    public bool Rejected(ulong id, bool success) =>
        Send(new() { Kind = ClockAction.Reply, Id = id, Accepted = Flag(success) }).Rejected != 0;

    public void Diagnostic(string message) =>
        Send(new() { Kind = ClockAction.Diagnostic }, System.Text.Encoding.UTF8.GetBytes(message + "\0"));

    public bool Ended(double duration, long read = -1, long size = -1) =>
        Send(new() { Kind = ClockAction.End, Duration = duration, Read = read, Size = size }).Ended != 0;

    public (bool Ended, bool Resume) Drag(bool dragging, bool paused = false)
    {
        var reply = Send(new() { Kind = ClockAction.Drag, Dragging = Flag(dragging), Paused = Flag(paused) });
        return (reply.Ended != 0, reply.Resume != 0);
    }

    public bool Observe(double at, bool seeking, bool? eof, bool restart = false, double duration = 0, bool paused = false,
        long read = -1, long size = -1) =>
        Send(new()
        {
            Kind = ClockAction.Sample, Position = at, Duration = duration, Seeking = Flag(seeking), Read = read, Size = size,
            Eof = eof is bool end ? Flag(end) : (byte)2, Restart = Flag(restart), Paused = Flag(paused),
        }).Show != 0;
}
