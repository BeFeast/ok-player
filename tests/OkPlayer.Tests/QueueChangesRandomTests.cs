using System.Globalization;
using System.Reflection;
using System.Text;
using OkPlayer.Core;

namespace OkPlayer.Tests;

/// <summary>Random steps in and after a private session, on the real <see cref="Playlist"/> and <see cref="QueueChanges"/>. What
/// has to hold is worked out from the names alone, without either of them. The same sequence is run twice: the changes are
/// brought over after every step, and only where a session begins, which has to give the same rows.</summary>
public sealed class QueueChangesRandomTests
{
    private enum Act { PlayNext, Append, Remove, Move, Clear, Next, Previous, Shuffle, Repeat, Begin, End }

    /// <param name="Names">For the two ways to put something in.</param>
    /// <param name="A">An index, modulo the number of rows.</param>
    private sealed record Step(Act Act, string[] Names, int A = 0, int B = 0)
    {
        public override string ToString() => Act switch
        {
            Act.PlayNext or Act.Append => $"{Act}({string.Join(',', Names.Select(Short))})",
            Act.Remove => $"Remove({A})",
            Act.Move => $"Move({A},{B})",
            _ => Act.ToString(),
        };
    }

    private sealed record Case(string[] Rows, int Waits, bool Shuffle, int Seed, Step[] Steps)
    {
        public int Size => (Steps.Length * 10) + Rows.Length + (Shuffle ? 1 : 0);
    }

    private const string Folder = "/films/", Elsewhere = "/other/";

    private static readonly string[] Pool =
        [Folder + "a", Folder + "b", Folder + "c", Folder + "d", Folder + "n", Elsewhere + "x", Elsewhere + "y"];

    private static string Short(string path) => path[(path.LastIndexOf('/') + 1)..];

    private static string Show(IEnumerable<string> rows) => string.Join(' ', rows.Select(Short));

    private static Case Make(Random random)
    {
        string[] rows = [.. Enumerable.Range(0, random.Next(1, 9)).Select(_ => Pool[random.Next(4)])];
        var steps = new List<Step> { new(Act.Begin, []) };
        bool session = true;
        for (int left = random.Next(2, 14); left > 0; left--)
        {
            int kind = random.Next(100);
            Act act = kind switch
            {
                < 18 => Act.PlayNext, < 32 => Act.Append, < 48 => Act.Remove, < 60 => Act.Move, < 64 => Act.Clear,
                < 72 => Act.Next, < 77 => Act.Previous, < 82 => Act.Shuffle, < 85 => Act.Repeat,
                _ => session ? Act.End : Act.Begin,
            };
            session = act switch { Act.Begin => true, Act.End => false, _ => session };
            string[] names = act is Act.PlayNext or Act.Append
                ? [.. Enumerable.Range(0, random.Next(3) == 0 ? random.Next(2, 4) : 1).Select(_ => Pool[random.Next(Pool.Length)])] : [];
            steps.Add(new(act, names, random.Next(8), random.Next(8)));
        }
        return new(rows, random.Next(rows.Length), random.Next(4) == 0, random.Next(), [.. steps]);
    }

    private static readonly FieldInfo Chance = typeof(Playlist).GetField("_rng", BindingFlags.NonPublic | BindingFlags.Instance)!;

    /// <summary>What the names say about the queue that comes back.</summary>
    private sealed class Expected(string[] rows, string waits)
    {
        /// <summary>From before the session, or put in by the viewer outside of one, and not taken out by them.</summary>
        public HashSet<string> May { get; } = [.. rows];
        public HashSet<string> Untouched { get; } = [.. rows];
        public HashSet<string> Chosen { get; } = []; // at any time outside of a session
        public bool Gone { get; private set; }
        public bool Outside { get; private set; } // the viewer has chosen something of another folder

        public void PutIn(IEnumerable<string> names)
        {
            foreach (string name in names)
            {
                May.Add(name);
                Chosen.Add(name);
                Untouched.Remove(name);
                Outside |= name.StartsWith(Elsewhere, StringComparison.Ordinal);
            }
        }

        public void Changed(IReadOnlyList<string> before, IReadOnlyList<string> after)
        {
            foreach (string name in before.Distinct())
            {
                int left = after.Count(row => row == name);
                if (left < before.Count(row => row == name))
                    Untouched.Remove(name);
                if (left > 0)
                    continue;
                May.Remove(name);
                Gone |= name == waits;
            }
        }

        public IEnumerable<string> Wrong(string[] rows, bool tookOut, Playlist? back)
        {
            if (tookOut != Gone)
                yield return Gone ? "5: it waits although every row of it was taken out" : "5: the queue goes although a row is left";
            if (Gone || back is null)
                yield break;
            if (back.Items.FirstOrDefault(row => !May.Contains(row)) is { } extra)
                yield return rows.Contains(extra) || Chosen.Contains(extra) ? "4: what was taken out comes back" : "1, 2: something of a session is in it";
            if (!Outside && back.Origin.Kind != QueueOriginKind.Folder)
                yield return "1: something of a session is in its origin";
            string[] now = [.. back.Items.Where(Untouched.Contains)], then = [.. rows.Where(Untouched.Contains)];
            if (!now.Order(StringComparer.Ordinal).SequenceEqual(then.Order(StringComparer.Ordinal)))
                yield return "3: another number of rows that nobody touched";
            else if (!now.SequenceEqual(then))
                yield return "3: another order of rows that nobody touched";
            if (back.Current != waits)
                yield return "5: it waits at something else";
            if (back.Shuffle && !back.ShuffledOrder.Order().SequenceEqual(Enumerable.Range(0, back.Count)))
                yield return "6: the play order has not every row once";
        }
    }

    /// <param name="each">Bring the changes over after every step.</param>
    /// <param name="wrong">Gets what is wrong after a step, with the queue that would come back.</param>
    /// <returns>The queue that would come back after every step.</returns>
    private static List<string> Run(Case test, bool each, Action<string, string>? wrong)
    {
        int[] order = [.. Enumerable.Range(0, test.Rows.Length)];
        new Random(test.Seed).Shuffle(order);
        Playlist Queue() => Playlist.Restore(test.Rows, test.Waits, test.Shuffle ? order : [], RepeatMode.Off);
        Playlist live = Queue(), kept = Queue();
        Chance.SetValue(live, new Random(test.Seed));
        var chance = new Random(test.Seed + 1);
        QueueChanges Since() => new(live, row => row, random: chance);
        var expected = new Expected(test.Rows, test.Rows[test.Waits]);
        QueueChanges? since = null;
        bool session = false, gone = false;
        List<string> all = [];

        void BringOver()
        {
            if (since is null || gone)
                return;
            if (since.TookOut(kept))
                gone = true;
            else if (since.Onto(kept) is { } changed)
                (kept, since) = (changed, Since());
        }

        foreach (Step step in test.Steps)
        {
            string[] before = [.. live.Items];
            if (step.Act == Act.Begin && !session)
            {
                BringOver(); // as the player does it
                (session, since) = (true, null);
            }
            else if (step.Act == Act.End && session)
            {
                (session, since) = (false, Since());
            }
            else if (step.Act is Act.PlayNext or Act.Append)
            {
                if (live.Count + step.Names.Length > 8)
                    continue;
                string[] put = [.. step.Names.Where(name => name != live.Current
                    && (step.Act == Act.PlayNext || !before.Contains(name))).Distinct()];
                live.QueueInsert(live.Current!, step.Names, step.Act == Act.PlayNext ? QueueInsertMode.PlayNext : QueueInsertMode.Append);
                if (!session)
                    expected.PutIn(put);
            }
            else if (step.Act == Act.Move)
            {
                int from = step.A % live.Count;
                if (live.Reorder(from, step.B % live.Count) && !session)
                    expected.Untouched.Remove(before[from]);
            }
            else if (step.Act is Act.Remove or Act.Clear)
            {
                _ = step.Act == Act.Clear ? live.ClearQueue() : live.Remove(step.A % live.Count);
                if (!session)
                    expected.Changed(before, live.Items);
            }
            else if (step.Act is Act.Next or Act.Previous)
            {
                _ = step.Act == Act.Next ? live.Next() : live.Prev();
            }
            else if (step.Act == Act.Shuffle)
            {
                live.Shuffle = !live.Shuffle;
            }
            else if (step.Act == Act.Repeat)
            {
                live.Repeat = live.Repeat == RepeatMode.All ? RepeatMode.Off : RepeatMode.All;
            }

            if (each)
                BringOver();
            bool tookOut = gone || since?.TookOut(kept) == true;
            Playlist? back = tookOut ? null : since?.Onto(kept) ?? kept;
            string shown = back is null ? "nothing" : $"[{Show(back.Items)}] at {back.CurrentIndex}";
            all.Add(back is { Shuffle: true } ? $"{shown}, plays {string.Join(' ', back.ShuffledOrder)}" : shown);
            if (step.Act == Act.PlayNext && !session && back is { Current: { } waits })
            {
                List<string> plays = back.Shuffle ? [.. back.ShuffledOrder.Select(index => back.Items[index])] : [.. back.Items];
                int from = back.Shuffle ? back.ShuffledOrder.ToList().IndexOf(back.CurrentIndex) : back.CurrentIndex;
                if (step.Names.Any(name => name != waits && name != live.Current && plays.LastIndexOf(name) < from))
                    wrong?.Invoke("7: what is to play next stands before what waits", shown);
            }
            foreach (string what in expected.Wrong(test.Rows, tookOut, back))
                wrong?.Invoke(what, $"{shown}, the one that plays on is [{Show(live.Items)}]");
        }
        return all;
    }

    /// <summary>What is wrong with this sequence, by its name, and where it shows first.</summary>
    private static Dictionary<string, string> Check(Case test)
    {
        var found = new Dictionary<string, string>();
        List<string>[] all = [[], []];
        foreach (bool each in new[] { false, true })
        {
            string when = each ? "after every step" : "at the end";
            try
            {
                all[each ? 1 : 0] = Run(test, each, (what, how) => found.TryAdd($"{what} ({when})", how));
            }
            catch (Exception e) when (e is ArgumentException or KeyNotFoundException or InvalidOperationException or IndexOutOfRangeException)
            {
                found.TryAdd($"0: {e.GetType().Name} ({when})", e.Message);
            }
        }
        if (all[0].Count == all[1].Count && !all[0].SequenceEqual(all[1]))
        {
            // Shuffle is a matter of chance; what is in the queue is not.
            string Rows(string shown) => shown.Split(',')[0];
            int at = 0;
            while (at < all[0].Count && Rows(all[0][at]) == Rows(all[1][at]))
                at++;
            if (at < all[0].Count)
                found.TryAdd("8: the rows differ", $"at the end {all[0][at]}, after every step {all[1][at]}");
        }
        return found;
    }

    /// <summary>The shortest sequence that still shows it.</summary>
    private static (Case Test, string How) Shrink(Case test, string what, string how)
    {
        for (bool shorter = true; shorter;)
        {
            shorter = false;
            foreach (Case next in Shorter(test))
            {
                if (next.Size >= test.Size || !Check(next).TryGetValue(what, out string? shown))
                    continue;
                (test, how, shorter) = (next, shown, true);
                break;
            }
        }
        return (test, how);
    }

    private static IEnumerable<Case> Shorter(Case test)
    {
        for (int i = 1; i < test.Steps.Length; i++) // the first one begins the session
        {
            yield return test with { Steps = [.. test.Steps[..i], .. test.Steps[(i + 1)..]] };
            for (int j = i + 1; j < test.Steps.Length; j++)
                yield return test with { Steps = [.. test.Steps[..i], .. test.Steps[(i + 1)..j], .. test.Steps[(j + 1)..]] };
        }
        if (test.Shuffle)
            yield return test with { Shuffle = false };
        for (int i = 0; test.Rows.Length > 1 && i < test.Rows.Length; i++)
            if (i != test.Waits)
                yield return test with
                {
                    Rows = [.. test.Rows[..i], .. test.Rows[(i + 1)..]], Waits = i < test.Waits ? test.Waits - 1 : test.Waits,
                };
    }

    private static string Report(int seed, int count, out bool failed)
    {
        var random = new Random(seed);
        var seen = new SortedDictionary<string, (int Times, Case Shortest, string How)>(StringComparer.Ordinal);
        for (int i = 0; i < count; i++)
        {
            Case test = Make(random);
            foreach (var (what, how) in Check(test))
            {
                bool first = !seen.TryGetValue(what, out var known);
                // The first ones are enough to come to a short one.
                if (first || known.Times < 40)
                {
                    var small = Shrink(test, what, how);
                    if (first || small.Test.Size < known.Shortest.Size)
                        known = (known.Times, small.Test, small.How);
                }
                seen[what] = known with { Times = known.Times + 1 };
            }
        }
        var text = new StringBuilder().Append(CultureInfo.InvariantCulture, $"seed {seed}, {count} sequences\n");
        foreach (var (what, (times, test, how)) in seen)
            text.Append(CultureInfo.InvariantCulture, $"{what}: {times}\n   [{Show(test.Rows)}] waits at {test.Waits}{(test.Shuffle ? ", shuffled" : "")}: "
                + $"{string.Join(' ', test.Steps.Select(step => step.ToString()))}\n   {how}\n");
        failed = seen.Count > 0;
        return text.ToString();
    }

    [Fact]
    public void Random_steps_in_and_after_private_sessions_leave_the_queue_from_before_right()
    {
        string report = Report(seed: 1675, count: 2000, out bool failed);
        Assert.False(failed, report);
    }

    [Theory]
    [InlineData("a", "b", 0, +1, false)]
    [InlineData("b", "a", 1, -1, false)]
    [InlineData("b", "a", 1, +1, true)]
    public void SetCurrent_PlayableStepReshufflesOnlyWhenNextWraps(
        string current, string target, int targetIndex, int direction, bool wraps)
    {
        var p = new Playlist(["b", "a", "hidden"], "a", new ScriptedRandom(0, 1, 2, 1), sort: false)
        {
            Shuffle = true,
            Repeat = RepeatMode.All,
        };
        if (current == "b")
            Assert.True(p.SetCurrent("b", stepIndex: 0));
        Assert.Equal(new[] { 1, 2, 0 }, p.ShuffledOrder); // A, hidden, B

        Assert.True(p.SetCurrent(target, targetIndex, direction));

        Assert.Equal(target, p.Current);
        Assert.Equal(wraps ? new[] { 1, 0, 2 } : new[] { 1, 2, 0 }, p.ShuffledOrder);
    }

    private sealed class ScriptedRandom(params int[] values) : Random
    {
        private readonly Queue<int> _values = new(values);

        public override int Next(int maxValue) => _values.Dequeue();
    }

    /// <summary>What changes a queue, and how a random step does it. Names are of the list by then.</summary>
    private static readonly Dictionary<string, Action<Playlist, Random, Dictionary<string, string>>> Changes = new()
    {
        ["set_Shuffle(Boolean)"] = (queue, random, _) => queue.Shuffle = random.Next(2) == 0,
        ["set_Repeat(RepeatMode)"] = (queue, random, _) => queue.Repeat = (RepeatMode)random.Next(3),
        ["QueueInsert(String, IEnumerable`1, QueueInsertMode)"] = (queue, random, _) => queue.QueueInsert(
            queue.Current!, [.. Enumerable.Range(0, random.Next(1, 4)).Select(_ => random.Next(3) == 0 ? One(queue, random) : Pool[random.Next(Pool.Length)])],
            (QueueInsertMode)random.Next(2)),
        ["PlayAgainAtEnd(String)"] = (queue, random, _) => queue.PlayAgainAtEnd(One(queue, random)),
        ["Reorder(Int32, Int32)"] = (queue, random, _) => queue.Reorder(random.Next(queue.Count), random.Next(queue.Count + 2)),
        ["PlayNext(Int32)"] = (queue, random, _) => queue.PlayNext(random.Next(queue.Count)),
        ["Remove(Int32)"] = (queue, random, _) => queue.Remove(random.Next(queue.Count)),
        ["RemoveMedia(String)"] = (queue, random, _) => queue.RemoveMedia(One(queue, random)),
        ["ClearQueue()"] = (queue, random, _) =>
        {
            if (random.Next(4) == 0) // else the other steps have little to do
                queue.ClearQueue();
        },
        ["Withdraw(IReadOnlySet`1)"] = (queue, random, _) =>
        {
            string gone = One(queue, random);
            if (queue.Items.Any(item => item != gone)) // the player closes one that is empty
                queue.Withdraw(new HashSet<string> { gone });
        },
        ["Rename(String, String)"] = (queue, random, rows) =>
        {
            string from = One(queue, random), to = $"location-{rows.Count}";
            rows[to] = rows.GetValueOrDefault(from, from);
            queue.Rename(from, to);
        },
        ["SetCurrent(String, Nullable`1, Int32)"] = (queue, random, _) => queue.SetCurrent(One(queue, random)), // only what plays
        ["Next()"] = (queue, _, _) => queue.Next(),
        ["Prev()"] = (queue, _, _) => queue.Prev(),
    };

    private static string One(Playlist queue, Random random) => queue.Items[random.Next(queue.Count)];

    /// <summary>These change nothing that comes back with the queue: they ask, or say what it was made of.</summary>
    private static readonly HashSet<string> Others =
    [
        "get_ShuffledOrder()", "get_Items()", "get_Count()", "get_CurrentIndex()", "get_Repeat()", "get_Follower()",
        "set_Follower(QueueChanges)", "get_Origin()", "set_Origin(QueueOrigin)", "get_Shuffle()", "get_Current()",
        "get_PeekNext()", "get_PeekNextIndex()", "get_PeekPrev()", "get_HasNext()", "get_HasPrev()", "get_AutoAdvanceTarget()",
        "AutoAdvanceOver(Func`2)", "Contains(String)", "NextWithout(IReadOnlySet`1)", "get_OfFolder()",
        "set_OfFolder(Boolean)",
        "PlayLike(RepeatMode, Boolean, Playlist)", // on purpose: the viewer has not done it, and the other one plays so already
    ];

    /// <summary>A new way to change a queue, also one of a name that is there, has to tell <see cref="QueueChanges"/>, and to be in the test below.</summary>
    [Fact]
    public void Every_member_of_a_queue_is_known_to_change_it_or_not()
    {
        var members = typeof(Playlist)
            .GetMethods(BindingFlags.Instance | BindingFlags.Public | BindingFlags.NonPublic | BindingFlags.DeclaredOnly)
            .Where(method => !method.IsPrivate)
            .Select(method => $"{method.Name}({string.Join(", ", method.GetParameters().Select(one => one.ParameterType.Name))})");
        Assert.Equal(Changes.Keys.Concat(Others).Order(StringComparer.Ordinal), members.Order(StringComparer.Ordinal));
    }

    /// <summary>The steps that were told, taken again in a copy where nothing waits, give the queue itself.</summary>
    [Fact]
    public void No_change_of_a_queue_goes_untold()
    {
        var random = new Random(1675);
        for (int turn = 0; turn < 3000; turn++)
        {
            string[] items = [.. Enumerable.Range(0, random.Next(1, 7)).Select(_ => Pool[random.Next(4)])];
            var rows = new Dictionary<string, string>();
            string RowOf(string item) => rows.GetValueOrDefault(item, item);
            Playlist queue = Playlist.Restore(items, random.Next(items.Length), [], RepeatMode.Off);
            Chance.SetValue(queue, new Random(turn)); // a red run has to be red again
            Playlist copy = Playlist.Restore(items, -1, [], RepeatMode.Off);
            var changes = new QueueChanges(queue, RowOf, random: new Random(turn));
            var taken = new List<string>();
            for (int step = 0; step < 8; step++)
            {
                var (name, change) = Changes.ElementAt(random.Next(Changes.Count));
                change(queue, random, rows);
                taken.Add($"{name} -> {Show(queue.Items)}");
                Playlist again = changes.Onto(copy) ?? copy;
                string what = $"turn {turn}, [{Show(items)}] {string.Join("; ", taken)}: [{Show(queue.Items)}], again [{Show(again.Items)}]";
                Assert.True(queue.Items.Select(RowOf).SequenceEqual(again.Items.Select(RowOf)), what);
                // One that was put in has its name of now. The others are renamed in the copy by the player.
                Assert.True(again.Items.All(item => items.Contains(item) || queue.Items.Contains(item)), what);
                Assert.True((queue.Shuffle, queue.Repeat) == (again.Shuffle, again.Repeat), what);
                Assert.True(!again.Shuffle || again.ShuffledOrder.Order().SequenceEqual(Enumerable.Range(0, again.Count)), what);
            }
        }
    }

    /// <summary>The long run, on request: <c>OKP_RANDOM_QUEUES</c> is "seed count", and <c>OKP_RANDOM_REPORT</c> a file.</summary>
    [Fact]
    public void A_long_run_reports_what_it_finds()
    {
        if (Environment.GetEnvironmentVariable("OKP_RANDOM_QUEUES") is not { Length: > 0 } wish)
            return;
        int[] numbers = [.. wish.Split(' ').Select(number => int.Parse(number, CultureInfo.InvariantCulture))];
        File.WriteAllText(Environment.GetEnvironmentVariable("OKP_RANDOM_REPORT")!, Report(numbers[0], numbers[1], out _));
    }
}
