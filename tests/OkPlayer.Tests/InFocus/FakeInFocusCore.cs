using System.Collections.Concurrent;
using OkPlayer.Core.Ffi;
using OkPlayer.Core.InFocus;

namespace OkPlayer.Tests.InFocus;

/// <summary>Answers with JSON as the shared core writes it, read by the decoder of the real bindings.</summary>
internal sealed class FakeInFocusCore : IInFocusCore
{
    public Func<string, string?> Local = _ => null;
    public Func<double, bool, string?> Scene = (_, _) => null;
    public Func<string, int?, string?> Stream = (_, _) => null;
    public Func<string, double, string?> People = (_, _) => null;
    public Func<string, int, byte[]?> Image = (_, _) => null;

    /// <summary>Every call in order, such as <c>scene 12</c>.</summary>
    public ConcurrentQueue<string> Calls { get; } = new();

    /// <summary>Threads the core was called on.</summary>
    public ConcurrentQueue<int> Threads { get; } = new();

    public IEnumerable<string> Scenes => Calls.Where(call => call.StartsWith("scene", StringComparison.Ordinal));

    public FilmDetails? LocalFilm(string path) => Film(Ask("local", () => Local(path)));

    public FilmDetails? StreamFilm(string location, int? actor) =>
        Film(Ask(actor is null ? "stream" : $"actor {actor}", () => Stream(location, actor)));

    public SceneNotes? SceneAt(double seconds, bool originalAudio) =>
        Ask(FormattableString.Invariant($"scene {seconds}"), () => Scene(seconds, originalAudio)) is { } json
            ? CoreJson.Decode(json, JellyfinJson.Default.SceneNotes) : null;

    public JellyfinPeople? PeopleAt(string location, double seconds) =>
        Ask("people", () => People(location, seconds)) is { } json
            ? CoreJson.Decode(json, JellyfinJson.Default.JellyfinPeople) : null;

    public byte[]? Portrait(string location, int actor) => Ask($"portrait {actor}", () => Image(location, actor));

    private static FilmDetails? Film(string? json) =>
        json is null ? null : CoreJson.Decode(json, JellyfinJson.Default.FilmDetails);

    private T Ask<T>(string call, Func<T> answer)
    {
        Calls.Enqueue(call);
        Threads.Enqueue(Environment.CurrentManagedThreadId);
        return answer();
    }
}

/// <summary>One thread with a queue, like the dispatcher of the app.</summary>
internal static class UiThread
{
    private sealed class Queue : SynchronizationContext
    {
        public readonly BlockingCollection<(SendOrPostCallback, object?)> Work = [];

        public override void Post(SendOrPostCallback d, object? state) => Work.Add((d, state));
    }

    public static void Run(Func<Task> test)
    {
        var before = SynchronizationContext.Current;
        var queue = new Queue();
        SynchronizationContext.SetSynchronizationContext(queue);
        try
        {
            Task task = test();
            var deadline = DateTime.UtcNow.AddSeconds(20);
            while (!task.IsCompleted)
            {
                if (queue.Work.TryTake(out var item, 50))
                    item.Item1(item.Item2);
                Assert.True(DateTime.UtcNow < deadline, "the session never settled");
            }
            task.GetAwaiter().GetResult();
        }
        finally
        {
            SynchronizationContext.SetSynchronizationContext(before);
        }
    }

    public static async Task Until(Func<bool> condition)
    {
        while (!condition())
            await Task.Delay(2);
    }
}
