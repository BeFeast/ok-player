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
    private bool _accepted, _seeking, _lost, _readerLost, _failed, _repeat;
    private double _target, _played, _last = -1;
    private long _asked, _sampled;
    private int _steps;

    public double Played => Place(false);
    public double Leaving => Place(true);
    public double? Settled => _pending is null ? _played : null;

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

    public void Diagnostic(string message) => CheckConnection(System.Text.Encoding.UTF8.GetBytes(message + "\0"));

    private unsafe void CheckConnection(byte[]? diagnostic = null)
    {
        if (!_native)
            return;
        fixed (byte* source = _source)
        fixed (byte* text = diagnostic)
            try
            {
                bool lost = NativeMethods.okp_seek_lost(source, text) != 0;
                // A reader can still report the same break after playback has resumed.
                if (lost && !_readerLost && !_lost)
                {
                    _lost = true;
                    _last = -1;
                    _steps = 0;
                }
                if (diagnostic is null)
                    _readerLost = lost;
            }
            catch (EntryPointNotFoundException) { _native = false; }
    }

    /// <summary>False ends must neither mark a film watched nor trigger auto-advance.</summary>
    public bool Ended(double duration)
    {
        CheckConnection();
        // A seek to the end need never produce a settled sample. A short stop
        // still goes to the view, which distinguishes it from a watched film.
        if (!_lost && _pending is not null && duration > 0 && _target >= duration - 1)
        {
            _played = _target;
            _pending = null;
        }
        _failed = _pending is not null;
        return !_lost;
    }

    /// <summary>Record playback even during a drag. Return whether to move the thumb now.</summary>
    public bool Observe(double at, bool seeking, bool? eof, bool restart = false, bool scrubbing = false)
    {
        if (_pending is not null && !_accepted)
            return false;
        // A restart can be the first observation after the command. Keep following
        // its clock even when a lost connection requires more than one step.
        _seeking |= seeking || restart;
        if (eof == true)
            _failed = _pending is not null;
        if (_pending is not null && !_seeking && !_failed)
            return false; // a command reply alone does not mean the picture has arrived
        int steps = seeking || eof != false ? -1 : 2;
        CheckConnection();
        if (_native)
        {
            try
            {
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
        _failed = _lost = false;
        return !scrubbing;
    }
}
