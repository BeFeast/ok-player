using System.Text.Json;
using System.Text.Json.Serialization.Metadata;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Jellyfin;

/// <summary>
/// The app's Jellyfin account: sign-in, the saved sign-in, and requests to the shared core, one at a time. Call it
/// from the UI thread; the requests themselves run elsewhere. An action throws a <see cref="JellyfinException"/>
/// with a message for the viewer, or an <see cref="OperationCanceledException"/> when the account or the private
/// session changed under it.
/// </summary>
/// <param name="connect">Opens a session of the core.</param>
/// <param name="isPrivate">Whether a private session is on. It neither reads nor changes the saved sign-in, and
/// the core asks the server for no viewing data.</param>
/// <param name="log">Takes one line about what happened, without addresses, names or titles.</param>
/// <param name="history">Where to keep what was watched, or null to keep nothing.</param>
/// <param name="filmEvent">Tells the core what happens to a film, for tests.</param>
/// <param name="songWithdrawn">Asks the core whether a song opens no more, for tests.</param>
public sealed partial class JellyfinService(
    Func<IJellyfinTransport> connect, IJellyfinSessionStore store, Func<bool> isPrivate, Action<string> log,
    JellyfinHistoryPlace? history = null, Func<string, bool>? filmEvent = null,
    Func<string, bool>? songWithdrawn = null) : IDisposable
{
    internal const string SignInFirst = "Sign in to Jellyfin first.";
    internal const string StillSaved = " Your sign-in is still saved.";
    internal const string StillSignedIn = " You are still signed in.";

    private sealed class Session(IJellyfinTransport transport)
    {
        public readonly IJellyfinTransport Transport = transport;
        // Every request passes the first and then, unless that was all, the second. The first never waits for the server.
        public readonly SerialWorker Places = new("Jellyfin places");
        public readonly SerialWorker Requests = new("Jellyfin requests");
        public string? User;
        public bool Private;   // the policy the core applies now
        public bool DeferredPrivatePolicy;
        public bool Saved;     // the sign-in on disk is this one
        public readonly HashSet<string> Streams = []; // the locations this account was given
    }

    private volatile Session? _session;
    private bool _ready;
    private JellyfinException? _owed; // why the core has no policy, and shows nothing: the server did not answer (#1673)
    private bool _toldPrivate;        // the private session as it was when Changed said so
    private Task? _sending;           // a policy that is on its way
    private bool _telling;            // Changed is on its way: no policy is sent again by those who hear it
    private Task<bool>? _restoring;

    /// <summary>The account or its libraries changed: everything listed before is void.</summary>
    public event Action? Changed;

    /// <summary>The account is being signed out or replaced.</summary>
    public event Action? SignedOut;

    internal bool DeferringPolicy => _session is { DeferredPrivatePolicy: true };

    /// <summary>A policy refresh would revoke the reader of the current album or playlist.</summary>
    public Func<bool>? KeepQueuePlaying { get; init; }

    /// <summary>The server refuses a folder that it had listed. The account and everything of its other folders stay. Told
    /// with the songs that came from there, which open no more. What the server lists itself, such as what to continue, may
    /// have had titles of it.</summary>
    public event Action<IReadOnlyCollection<string>>? Refused;

    /// <summary>The name of the signed-in account, or null.</summary>
    public string? User => _ready ? _session?.User : null;

    public IReadOnlyList<JellyfinEntry> Libraries { get; private set; } = [];

    /// <summary>The account is there, and nothing of it is listed: the server has not answered for the private session as it
    /// is now. The next request asks it first.</summary>
    public bool AwaitsServer => _ready && _owed is not null;

    /// <summary>Something the viewer should know: why the account is gone, or what a sign-in left undone.</summary>
    public string? Notice { get; private set; }

    public void DismissNotice() => Notice = null;

    /// <summary>The last logout that still talks to the server.</summary>
    internal Task Retiring { get; private set; } = Task.CompletedTask;

    /// <summary>Why Jellyfin cannot be used at all, or null.</summary>
    public string? CoreProblem()
    {
        if (_session is not null)
            return null;
        try
        {
            connect().Dispose();
            return null;
        }
        catch (OkpCoreException e)
        {
            return Unavailable(e).Message;
        }
    }

    /// <summary>Sign in with a password. A sign-in saved before is replaced, also when this one is not kept.</summary>
    public async Task SignInAsync(string server, string username, string password, bool remember)
    {
        (server, username) = (server.Trim(), username.Trim());
        if (server.Length == 0)
            throw new JellyfinException(JellyfinFailureKind.InvalidInput, "Enter the address of your Jellyfin server.");
        if (username.Length == 0)
            throw new JellyfinException(JellyfinFailureKind.InvalidInput, "Enter your Jellyfin username.");
        if (IsRemoteHttp(server))
            throw new JellyfinException(JellyfinFailureKind.InvalidInput,
                "Use an https:// address. OK Player does not send a password over an unencrypted connection.");

        Session session = await OpenAsync(JellyfinRequests.Login(server, username, password), saved: false);
        if (!isPrivate())
            await RememberAsync(session, remember);
    }

    /// <summary>Use the saved sign-in. False when there is none, or in a private session. Whoever asks while it is on its
    /// way gets the same outcome.</summary>
    public async Task<bool> RestoreAsync()
    {
        if (isPrivate())
            return false;
        if (_restoring is { } running)
            return await running;
        var restoring = _restoring = RestoreSavedAsync();
        try
        {
            return await restoring;
        }
        finally
        {
            _restoring = null;
        }
    }

    private async Task<bool> RestoreSavedAsync()
    {
        if (_session is not null)
            return false;
        if (await Task.Run(store.Load) is not { } saved || isPrivate() || _session is not null)
            return false;
        try
        {
            await OpenAsync(JellyfinRequests.Restore(saved), saved: true);
            return true;
        }
        catch (JellyfinException e) when (e.Kind is JellyfinFailureKind.Failed or JellyfinFailureKind.ServerChanged)
        {
            throw new JellyfinException(e.Kind, e.Message + StillSaved);
        }
    }

    /// <summary>Forget the account here at once and end the session on the server in the background.</summary>
    public async Task SignOutAsync()
    {
        bool forget = _session is { Saved: true } || !isPrivate();
        Notice = null;
        if (_session is null && history is not null)
        {
            await Retiring;
            await Task.Run(() =>
            {
                try
                {
                    using var transport = connect();
                    transport.Request(JellyfinRequests.Logout(true, history.Directory));
                }
                catch (Exception e)
                {
                    log($"jellyfin: logout failed ({e.GetType().Name})");
                }
            });
        }
        else
            Close(logout: true, explicitSignOut: true);
        log("jellyfin: signed out");
        if (forget && !await Task.Run(store.Forget))
            throw new JellyfinException(JellyfinFailureKind.Failed,
                "Signed out, but the saved sign-in could not be deleted from this computer.");
    }

    /// <summary>Read the libraries again.</summary>
    public async Task RefreshAsync()
    {
        if (_watching is not null || PlaylistPlays) // the core would lose track of the film, or withdraw the queue
            throw new JellyfinException(JellyfinFailureKind.Failed, "Library refresh is available after playback finishes.");
        await SendPolicyAsync(Current());
    }

    /// <summary>The private session was switched on or off.</summary>
    public async Task PrivateChangedAsync()
    {
        _staysOut = false;
        if (isPrivate())
        {
            ForgetViewing(); // at once, whatever the server is doing
            if (_open is { } film && _openAt is { } at) // while it is paused, a seek is the next thing that says where it is
                Tell(JellyfinRequests.FilmInPrivate(film, at, playing: false));
        }
        else if (_open is { } open)
        {
            Tell(JellyfinRequests.FilmInPublic(open));
        }
        ViewingChanged?.Invoke();
        if (!_ready || _session is not { } session)
            return;
        // AskAsync applies the pending policy before any private library request.
        // A switch alone must not withdraw a live decoder's grant.
        if (isPrivate() && !session.Private && KeepQueuePlaying?.Invoke() == true)
        {
            if (!session.DeferredPrivatePolicy)
            {
                session.DeferredPrivatePolicy = true;
                TellChanged(); // clear public shelves, even with a library window open
            }
            return;
        }
        if (session.Private != isPrivate())
            await SendPolicyAsync(session);
        else if (!isPrivate() && session.DeferredPrivatePolicy)
        {
            session.DeferredPrivatePolicy = false;
            TellChanged();
        }
    }

    /// <summary>The viewer started browsing. Recheck the private policy before using any listed ID.</summary>
    internal async Task ApplyDeferredPolicyAsync()
    {
        var session = Current();
        await SendPolicyAsync(session);
        RequireCurrent(session);
        if (!isPrivate() || !session.Private)
            throw new OperationCanceledException();
    }

    public async Task<IReadOnlyList<JellyfinVideo>> ContinueWatchingAsync() =>
        (await AskAsync(JellyfinRequests.Resume, JellyfinContract.Default.JellyfinItemsReply)).Items;

    public async Task<IReadOnlyList<JellyfinVideo>> RecentAsync() =>
        (await AskAsync(JellyfinRequests.Recent, JellyfinContract.Default.JellyfinItemsReply)).Items;

    public async Task<IReadOnlyList<JellyfinVideo>> SearchAsync(string query) =>
        (await AskAsync(JellyfinRequests.Search(query), JellyfinContract.Default.JellyfinItemsReply)).Items;

    /// <summary>One page of a folder. An offset other than 0 has to be the one the page before gave.</summary>
    /// <param name="root">The library the folder was reached through.</param>
    /// <param name="music">The albums of a Music library, or the songs of one of them.</param>
    public async Task<(IReadOnlyList<JellyfinEntry> Entries, long? Next)> ChildrenAsync(
        string root, string parent, long offset, bool music = false)
    {
        try
        {
            var page = await AskAsync(
                JellyfinRequests.Children(root, parent, offset, music), JellyfinContract.Default.JellyfinChildrenReply);
            return (page.Entries, page.NextOffset);
        }
        catch (JellyfinException e) when (e.Kind == JellyfinFailureKind.AccessDenied)
        {
            // The core has closed this folder and what only it led to. No new policy: that would end all the rest too.
            // The titles of a saved playlist came from no folder, and a film that is open goes on.
            string[] ended = [.. (_viewing?.SongStreams ?? []).Where(songWithdrawn ?? JellyfinClient.SongWithdrawn)];
            _viewing?.SongStreams.ExceptWith(ended);
            Refused?.Invoke(ended);
            throw;
        }
    }

    /// <summary>Posters as JPEG by id. One that is missing is left out.</summary>
    public async Task<IReadOnlyDictionary<string, byte[]>> ArtworksAsync(IReadOnlyCollection<string> ids) =>
        (await AskAsync(JellyfinRequests.Artworks(ids), JellyfinContract.Default.JellyfinImagesReply)).Images;

    /// <summary>Ask for the original file of a video that was listed for this account.</summary>
    /// <param name="version">One of the editions an earlier answer offered.</param>
    public async Task<JellyfinPlayResult> PlayAsync(JellyfinVideo video, string? version = null)
    {
        if (AwaitsServer && Current().Private == isPrivate())
            await AskServerAsync(); // what the core listed is gone, and it is searched for below
        JellyfinPlayReply reply;
        string? edition = video.Edition;
        int clearings = _clearings, policies = _policies;
        try
        {
            reply = await AskAsync(JellyfinRequests.Play(video.Id, version, edition), JellyfinContract.Default.JellyfinPlayReply);
        }
        catch (JellyfinException e) when (e.Message == JellyfinRequests.Refused)
        {
            // The core plays only what its latest lists hold, and a new search or policy replaces them.
            var found = (await SearchAsync(video.Title)).FirstOrDefault(listed => listed.Id == video.Id)
                ?? throw new JellyfinException(JellyfinFailureKind.Failed, "This title is not in your Jellyfin libraries any more.");
            video = found;
            policies = _policies;
            reply = await AskAsync(JellyfinRequests.Play(video.Id, version, edition), JellyfinContract.Default.JellyfinPlayReply);
        }
        // Another policy is on its way, as when the private session was switched, or has overtaken this answer on its way
        // here. It withdraws the location, and opening it would only end what plays or waits.
        if (_viewing is null || policies != _policies)
            throw new OperationCanceledException();
        if (reply.Versions is { Count: > 0 } versions)
            return new JellyfinPlayResult(null, versions);
        if (!JellyfinPlayback.IsStream(reply.Stream))
            throw Unreadable();
        Current().Streams.Add(reply.Stream!);
        // The position of the title fits only a title with a single edition. The core knows the file itself. A place that
        // the viewer cleared while the server answered is gone.
        double start = clearings != _clearings ? 0 : reply.ResumeAt ?? (reply.CanResume ? video.Position : 0);
        return new JellyfinPlayResult(
            new JellyfinPlayback(reply.Stream!, video.Title, start)
            {
                Video = video, Version = version ?? reply.Version,
            }, []);
    }

    /// <summary>End the session on this computer without waiting. The server keeps the sign-in. The app closes with
    /// <see cref="Shutdown"/>, which does not lose the place in a film.</summary>
    public void Dispose()
    {
        Session? session = _session;
        (_session, _ready, _owed, _sending, Libraries, _viewing, _watching, _last) = (null, false, null, null, [], null, null, null);
        session?.Transport.Dispose();
    }

    private async Task<Session> OpenAsync(string request, bool saved)
    {
        Close(logout: true);
        Notice = null;
        Session session;
        try
        {
            session = new Session(connect()) { Saved = saved };
        }
        catch (OkpCoreException e)
        {
            throw Unavailable(e);
        }
        _session = session;
        bool signedIn = false;
        try
        {
            var reply = await SendAsync(session, request);
            signedIn = true;
            session.User = Decode(reply, JellyfinContract.Default.JellyfinUserReply).User;
            await ApplyPolicyAsync(session);
            log(saved ? "jellyfin: saved sign-in restored" : "jellyfin: signed in");
            return session;
        }
        catch (Exception e)
        {
            log($"jellyfin: sign-in failed ({(e as JellyfinException)?.Kind.ToString() ?? e.GetType().Name})");
            if (_session == session)
                Close(logout: signedIn && !saved);
            throw;
        }
    }

    private async Task ApplyPolicyAsync(Session session)
    {
        EndWatching(finished: false); // the core starts over
        _viewing = null;
        _policies++;
        try
        {
            JellyfinLibrariesReply reply;
            do
            {
                session.DeferredPrivatePolicy = false;
                session.Private = isPrivate();
                _retentionDays = history?.RetentionDays() ?? 0;
                reply = Decode(await SendAsync(session,
                        JellyfinRequests.Visibility(session.Private, history?.Directory, _retentionDays)),
                    JellyfinContract.Default.JellyfinLibrariesReply);
            }
            while (session.Private != isPrivate()); // switched while the server was answering
            Libraries = reply.Libraries;
            _viewing = new Viewing(reply.Viewing, reply.Viewing && reply.Writable, reply.Sync, reply.RevokePending,
                reply.PlaylistProfile, [], [], session.Private);
            _ready = true;
        }
        catch (JellyfinException e) when (_session == session && _ready)
        {
            if (e.Kind == JellyfinFailureKind.CoreUnavailable)
            {
                Notice = session.Saved ? e.Message + StillSaved : e.Message;
                Close(logout: !session.Saved);
                throw;
            }
            // Without a policy the core shows nothing, and what was listed may be what the new one hides. The sign-in is still
            // good, and a film that is open goes on. An expired sign-in does not get here.
            bool told = _owed is not null && _toldPrivate == session.Private;
            (_owed, _toldPrivate) = (e, session.Private);
            (_viewing, Libraries) = (null, []); // also of a policy that went out before this one
            Notice = e.Message + StillSignedIn;
            if (!told)
                TellChanged();
            throw;
        }
        if (_owed is not null)
            (_owed, Notice) = (null, null);
        TellChanged();
    }

    /// <summary>Whoever hears it may ask for lists at once. When the server has just failed, they are told so.</summary>
    private void TellChanged()
    {
        _telling = true;
        try
        {
            Changed?.Invoke();
        }
        finally
        {
            _telling = false;
        }
    }

    /// <summary>With <see cref="AwaitsServer"/>: ask it once more, once for all who want that meanwhile. When it answers,
    /// <see cref="Changed"/> says so.</summary>
    public Task AskServerAsync()
    {
        Session session = Current();
        if (_owed is not { } why)
            return Task.CompletedTask;
        if (_telling && session.Private == isPrivate()) // it has failed just now
            return Task.FromException(new JellyfinException(why.Kind, why.Message));
        return SendPolicyAsync(session);
    }

    /// <summary>Send the policy, once for all who want the same one meanwhile.</summary>
    private Task SendPolicyAsync(Session session)
    {
        if (_sending is { } running && session.Private == isPrivate())
            return running;
        Task? sent = null;
        sent = OnceAsync();
        if (!sent.IsCompleted)
            _sending = sent;
        return sent;

        async Task OnceAsync()
        {
            try
            {
                await ApplyPolicyAsync(session);
            }
            finally
            {
                if (_sending == sent) // else it is of another account, or a later one
                    _sending = null;
            }
        }
    }

    private async Task RememberAsync(Session session, bool remember)
    {
        bool forgotten = await Task.Run(store.Forget);
        if (!remember)
        {
            if (!forgotten)
                Notice = "An older saved sign-in could not be deleted from this computer.";
            return;
        }
        bool saved = false;
        try
        {
            var reply = Decode(await SendAsync(session, JellyfinRequests.Credential),
                JellyfinContract.Default.JellyfinCredentialReply);
            if (isPrivate())
                return;
            saved = await Task.Run(() => store.Save(new JellyfinSavedSession(reply.Server, reply.Credential)));
        }
        catch (JellyfinException e) when (e.Kind != JellyfinFailureKind.Expired)
        {
            // Signed in all the same.
        }
        if (saved && _session != session)
        {
            await Task.Run(store.Forget); // signed out while the file was written
            throw new OperationCanceledException();
        }
        session.Saved = saved;
        if (!saved)
            Notice = "Signed in for this session only. The sign-in could not be saved.";
    }

    private Session Current() => _ready && _session is { } session
        ? session
        : throw new JellyfinException(JellyfinFailureKind.Expired, SignInFirst);

    private async Task<T> AskAsync<T>(string request, JsonTypeInfo<T> type)
    {
        Session session = Current();
        if (_owed is not null && session.Private == isPrivate())
        {
            await AskServerAsync();
            throw new OperationCanceledException(); // everything is listed anew
        }
        if (session.Private != isPrivate())
        {
            await SendPolicyAsync(session);
            throw new OperationCanceledException(); // what the caller refers to is gone
        }
        return Decode(await SendAsync(session, request), type);
    }

    /// <summary>Do the request on other threads, in the order of the calls. The core writes the place in a film as soon as
    /// the calls before this one have passed it, and does the rest when the requests before it are done. The UI thread may
    /// wait for it.</summary>
    /// <param name="wanted">Asked on a worker, before each of the two. False ends it: the answer is null.</param>
    /// <param name="failed">Makes an answer of an exception. Without it the task fails.</param>
    private static Task<JellyfinReply?> InTurn(
        Session session, string request, Func<bool> wanted, Func<Exception, JellyfinReply>? failed = null)
    {
        var answer = new TaskCompletionSource<JellyfinReply?>(TaskCreationOptions.RunContinuationsAsynchronously);
        void Do(Action step)
        {
            try
            {
                step();
            }
            catch (Exception e) when (failed is not null)
            {
                answer.SetResult(failed(e));
            }
            catch (Exception e)
            {
                answer.SetException(e);
            }
        }
        session.Places.Post(() => Do(() =>
        {
            if (!wanted())
            {
                answer.SetResult(null);
                return;
            }
            var ahead = session.Transport.Ahead(request);
            if (ahead is { Ask: null })
            {
                answer.SetResult(ahead);
                return;
            }
            string rest = ahead?.Ask is { } ask ? JellyfinRequests.Numbered(request, ask) : request;
            // Still in the turn among the places, so that both keep the same order.
            session.Requests.Post(() => Do(() => answer.SetResult(wanted() ? session.Transport.Request(rest) : null)));
        }));
        return answer.Task;
    }

    private async Task<JellyfinReply> SendAsync(Session session, string request)
    {
        var reply = await ExchangeAsync(session, request);
        if (reply.Error is { } error)
        {
            bool denied = reply.Body.TryGetProperty("accessDenied", out var flag) && flag.ValueKind == JsonValueKind.True;
            throw new JellyfinException(
                denied ? JellyfinFailureKind.AccessDenied
                : reply.ServerChanged ? JellyfinFailureKind.ServerChanged
                : JellyfinFailureKind.Failed, error);
        }
        return reply;
    }

    /// <summary>The reply may hold an error. An expired sign-in does not get that far.</summary>
    /// <param name="wanted">Asked on a worker when the request gets its turn. False cancels it unsent.</param>
    /// <param name="saves">It decides what is kept on this computer. It is done also when the account is left meanwhile, and
    /// <see cref="Saved"/> waits for it.</param>
    private async Task<JellyfinReply> ExchangeAsync(
        Session session, string request, Func<bool>? wanted = null, bool saves = false)
    {
        JellyfinReply reply;
        try
        {
            var sent = InTurn(session, request, () => saves || (_session == session && wanted?.Invoke() != false));
            if (saves)
                Keep(sent);
            reply = await sent ?? throw new OperationCanceledException();
        }
        catch (OkpCoreException e)
        {
            RequireCurrent(session);
            throw e.Failure == OkpCoreFailure.InvalidResponse ? Unreadable() : Unavailable(e);
        }
        catch (Exception e) when (e is not OperationCanceledException)
        {
            RequireCurrent(session);
            log($"jellyfin: request failed ({e.GetType().Name})"); // its message may quote the request
            throw Unreadable();
        }
        RequireCurrent(session);
        if (reply.Expired)
            throw await ExpireAsync(session, reply);
        return reply;
    }

    private async Task<JellyfinException> ExpireAsync(Session session, JellyfinReply reply)
    {
        bool forget = session.Saved && !isPrivate();
        Notice = forget
            ? "Your saved Jellyfin sign-in has expired. Sign in again."
            : reply.Error ?? "Sign in to Jellyfin again.";
        var expired = new JellyfinException(JellyfinFailureKind.Expired, Notice);
        Close(logout: false);
        if (forget)
            await Task.Run(store.Forget);
        return expired;
    }

    private void RequireCurrent(Session session)
    {
        if (_session != session)
            throw new OperationCanceledException();
    }

    /// <summary>Leave the session. A request still running finishes first, on its own.</summary>
    private void Close(bool logout, bool explicitSignOut = false)
    {
        if (_session is not { } session)
            return;
        EndWatching(finished: false); // goes out before the logout
        bool listed = _ready;
        // A private sign-in has no persistent profile to prove ownership on re-entry.
        // Expiry must retire the old queue even though no logout request is sent.
        if (listed && (logout || isPrivate()))
            SignedOut?.Invoke();
        (_session, _ready, _owed, _sending, Libraries, _viewing) = (null, false, null, null, [], null);
        var retired = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        Retiring = retired.Task;
        session.Places.Post(() =>
        {
            string request = JellyfinRequests.Logout(explicitSignOut, history?.Directory);
            try
            {
                if (logout && session.Transport.Ahead(request)?.Ask is { } ask)
                    request = JellyfinRequests.Numbered(request, ask);
            }
            catch (Exception e)
            {
                log($"jellyfin: logout failed ({e.GetType().Name})");
            }
            session.Requests.Post(() =>
            {
                try
                {
                    // A sign-in can succeed after the UI has left. Only this client's core knows whether it has a token.
                    if (logout)
                        session.Transport.Request(request);
                }
                catch (Exception e)
                {
                    log($"jellyfin: logout failed ({e.GetType().Name})");
                }
                finally
                {
                    session.Transport.Dispose();
                    retired.SetResult();
                }
            });
        });
        if (listed)
            Changed?.Invoke();
    }

    private static T Decode<T>(JellyfinReply reply, JsonTypeInfo<T> type)
    {
        try
        {
            return reply.Body.Deserialize(type) ?? throw Unreadable();
        }
        catch (JsonException)
        {
            throw Unreadable();
        }
    }

    private static JellyfinException Unreadable() =>
        new(JellyfinFailureKind.Failed, "Jellyfin gave an answer OK Player does not understand.");

    private JellyfinException Unavailable(OkpCoreException e)
    {
        log($"jellyfin: the shared core cannot be used ({e.Failure})");
        return new JellyfinException(JellyfinFailureKind.CoreUnavailable, e.Failure == OkpCoreFailure.LibraryMissing
            ? $"Jellyfin needs {OkpCore.LibraryFileName}, which is missing. Reinstall OK Player."
            : $"Jellyfin needs {OkpCore.LibraryFileName}, which does not work here. Reinstall OK Player.");
    }

    /// <summary>Plain HTTP to another computer. The core refuses it too, but advises Quick Connect, which this app
    /// does not have.</summary>
    private static bool IsRemoteHttp(string server) =>
        server.StartsWith("http://", StringComparison.OrdinalIgnoreCase)
        && !(Uri.TryCreate(server, UriKind.Absolute, out var uri) && uri.IsLoopback);
}
