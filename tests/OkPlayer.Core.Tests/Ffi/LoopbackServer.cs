using System.Collections.Concurrent;
using System.Net;
using System.Net.Sockets;
using System.Text;

namespace OkPlayer.Core.Tests.Ffi;

internal sealed record HttpCall(string Method, string Target, string Authorization, byte[] Body, string Range = "");

internal sealed record HttpAnswer(int Status, byte[] Body, string Headers = "")
{
    /// <summary>The part of a file the call asks for.</summary>
    public static HttpAnswer Part(HttpCall call, byte[] file)
    {
        var range = call.Range["bytes=".Length..].Split('-');
        var (first, last) = (int.Parse(range[0]), Math.Min(int.Parse(range[1]), file.Length - 1));
        return new HttpAnswer(206, file[first..(last + 1)],
            $"Content-Range: bytes {first}-{last}/{file.Length}\r\nETag: \"file\"\r\n");
    }

    public static HttpAnswer Json(string body, int status = 200) => new(status, Encoding.UTF8.GetBytes(body));
}

/// <summary>A plain HTTP server on this computer, for what the core sends over the network. One request per
/// connection. An answer that throws closes the connection, which the core reports as unavailable. It has threads of its
/// own, as another program would: with those of the pool it is silent for as long as the tests have taken them all.</summary>
internal sealed class LoopbackServer : IDisposable
{
    private readonly TcpListener _listener = new(IPAddress.Loopback, 0);
    private readonly Func<HttpCall, HttpAnswer> _answer;

    public LoopbackServer(Func<HttpCall, HttpAnswer> answer)
    {
        _answer = answer;
        _listener.Start();
        OnItsOwnThread(Accept);
    }

    public ConcurrentQueue<HttpCall> Calls { get; } = new();

    public ushort Port => (ushort)((IPEndPoint)_listener.LocalEndpoint).Port;

    public string Address => $"http://127.0.0.1:{Port}";

    public void Dispose() => _listener.Stop();

    private static void OnItsOwnThread(Action work) =>
        Task.Factory.StartNew(work, CancellationToken.None, TaskCreationOptions.LongRunning, TaskScheduler.Default);

    private void Accept()
    {
        try
        {
            while (true)
            {
                var client = _listener.AcceptTcpClient();
                OnItsOwnThread(() => Serve(client));
            }
        }
        catch (Exception e) when (e is SocketException or ObjectDisposedException or InvalidOperationException)
        {
            // Stopped.
        }
    }

    private void Serve(TcpClient client)
    {
        using (client)
        {
            var stream = client.GetStream();
            var call = Read(stream);
            Calls.Enqueue(call);
            var answer = _answer(call);
            stream.Write(Encoding.ASCII.GetBytes(
                $"HTTP/1.1 {answer.Status} Test\r\nContent-Length: {answer.Body.Length}\r\n{answer.Headers}Connection: close\r\n\r\n"));
            stream.Write(answer.Body);
        }
    }

    private static HttpCall Read(NetworkStream stream)
    {
        var head = new List<byte>();
        while (!(head.Count >= 4 && head[^4] == '\r' && head[^3] == '\n' && head[^2] == '\r' && head[^1] == '\n'))
        {
            var next = stream.ReadByte();
            if (next < 0)
                throw new EndOfStreamException();
            head.Add((byte)next);
        }
        var lines = Encoding.ASCII.GetString([.. head]).Split("\r\n");
        var request = lines[0].Split(' ');
        var headers = lines.Skip(1).Where(line => line.Contains(':'))
            .ToDictionary(line => line[..line.IndexOf(':')], line => line[(line.IndexOf(':') + 1)..].Trim(),
                StringComparer.OrdinalIgnoreCase);
        var body = new byte[int.Parse(headers.GetValueOrDefault("Content-Length", "0"))];
        stream.ReadExactly(body);
        return new HttpCall(request[0], request[1], headers.GetValueOrDefault("Authorization", ""), body,
            headers.GetValueOrDefault("Range", ""));
    }
}
