using OkPlayer.Core.Ffi;

namespace OkPlayer.Core;

/// <summary>Correlate seek replies with observations from a single libmpv open.
/// The shared core decides which clock readings and pending targets count.</summary>
public sealed class SeekPlace(string location, TimeProvider? clock = null)
{
    private readonly TimeProvider _clock = clock ?? TimeProvider.System;
    private readonly byte[] _source = System.Text.Encoding.UTF8.GetBytes(location + "\0");
    private bool _native = OkpCore.TryLoad(out _);
    private ulong? _pending;
    private bool _accepted, _seeking, _lost, _failed, _repeat;
    private double _target, _played, _last = -1;
    private long _asked, _sampled;
    private int _steps;

    public double Played => Place(false);
    public double Leaving => Place(true);

    private unsafe double Place(bool leaving)
    {
        if (_pending is null || !_native)
            return _played;
        long elapsed = leaving && !_failed && !_lost ? (long)_clock.GetElapsedTime(_asked).TotalMilliseconds : -1;
        fixed (byte* source = _source)
            try { return NativeMethods.okp_seek_place(source, _played, _target, elapsed, (byte)(_repeat ? 1 : 0)); }
            catch (EntryPointNotFoundException) { _native = false; return _played; }
    }

    public void Asked(ulong id, double target, bool resume = false, bool repeat = false)
    {
        _pending = id;
        _accepted = _seeking = _failed = false;
        _repeat = repeat;
        _target = target;
        _asked = _clock.GetTimestamp();
        _last = -1;
        _steps = 0;
        // The first picture at zero is not the place the viewer opened the film at.
        if (resume || repeat)
            _played = target;
    }

    public bool Rejected(ulong id, bool success)
    {
        if (id != _pending)
            return false;
        _accepted = success;
        if (!success)
            _pending = null;
        return !success;
    }

    public unsafe void Diagnostic(string message)
    {
        if (!_native || _lost)
            return;
        fixed (byte* text = System.Text.Encoding.UTF8.GetBytes(message + "\0"))
            try { _lost = NativeMethods.okp_seek_lost(null, text) != 0; }
            catch (EntryPointNotFoundException) { _native = false; }
    }

    /// <summary>False ends must neither mark a film watched nor trigger auto-advance.</summary>
    public bool Ended()
    {
        _failed = _pending is not null;
        return !_failed && (!_lost || _steps >= 2);
    }

    public unsafe bool Observe(double at, bool seeking, bool? eof, bool restart = false)
    {
        if (_pending is not null && !_accepted)
            return false;
        // A restart can be the first observation after the command. Keep following
        // its clock even when a lost connection requires more than one step.
        _seeking |= seeking || restart;
        if (eof == true)
            Ended();
        if (_pending is not null && !_seeking && !_failed)
            return false; // a command reply alone does not mean the picture has arrived
        int steps = seeking || eof != false ? -1 : 2;
        if (_native)
        {
            fixed (byte* source = _source)
                try
                {
                    _lost |= NativeMethods.okp_seek_lost(source, null) != 0;
                    steps = NativeMethods.okp_seek_sample((byte)(seeking ? 1 : 0), (byte)(eof == false ? 0 : 1),
                        _last, at, (ulong)_clock.GetElapsedTime(_sampled).TotalMilliseconds, (uint)_steps);
                }
                catch (EntryPointNotFoundException) { _native = false; }
        }
        if (_last != at || steps <= 0)
            _sampled = _clock.GetTimestamp();
        _last = steps < 0 ? -1 : at;
        _steps = Math.Max(0, steps);
        if (steps < 0 || ((_lost || _failed) && steps < 2))
            return false;
        _pending = null;
        _played = at;
        _failed = false;
        return true;
    }
}
