using CommunityToolkit.Mvvm.ComponentModel;
using Microsoft.UI.Dispatching;
using uniffi.cider_core;
using Windows.Storage;

namespace CiderTogether.Models;

/// <summary>
/// View state enumeration matching the Swift implementation.
/// </summary>
public enum ViewState
{
    Home,
    Creating,
    Joining,
    InRoom
}

/// <summary>
/// Joining progress state for the joining flow.
/// </summary>
public enum JoiningProgress
{
    Searching,
    Connecting,
    Timeout
}

/// <summary>
/// Main application state, matching the Swift AppState implementation.
/// Uses CommunityToolkit.Mvvm for observable properties.
/// </summary>
public partial class AppState : ObservableObject
{
    private readonly Session _session;
    private readonly DispatcherQueue _dispatcherQueue;
    private CancellationTokenSource? _pollingCts;
    private int _consecutiveFailures;
    private const int MaxConsecutiveFailures = 5;
    private bool _hasAppeared;
    private Task _roomChange = Task.CompletedTask;
    private int _joinAttempt;

    // Observable properties
    [ObservableProperty] private ViewState _viewState = ViewState.Home;
    [ObservableProperty] private JoiningProgress _joiningProgress = JoiningProgress.Searching;
    [ObservableProperty] private bool _ciderConnected;
    [ObservableProperty] private bool _isCheckingConnection;
    [ObservableProperty] private bool _isRequestingAccess;
    [ObservableProperty] private RoomState? _roomState;
    [ObservableProperty] private TrackInfo? _nowPlaying;
    [ObservableProperty] private PlaybackState? _playback;
    [ObservableProperty] private string? _errorMessage;
    [ObservableProperty] private string? _connectionError;
    [ObservableProperty] private bool _ciderDisconnected;
    [ObservableProperty] private bool _isPlaying;
    [ObservableProperty] private bool _isHost;
    [ObservableProperty] private bool _isInRoom;
    [ObservableProperty] private string? _joiningRoomCode;
    [ObservableProperty] private SyncStatus? _syncStatus;

    // Persisted settings
    public string DisplayName
    {
        get => ApplicationData.Current.LocalSettings.Values["DisplayName"] as string ?? "Listener";
        set
        {
            if (DisplayName != value)
            {
                ApplicationData.Current.LocalSettings.Values["DisplayName"] = value;
                OnPropertyChanged();
            }
        }
    }

    public string ApiToken
    {
        get => ApplicationData.Current.LocalSettings.Values["ApiToken"] as string ?? "";
        set
        {
            if (ApiToken != value)
            {
                ApplicationData.Current.LocalSettings.Values["ApiToken"] = value;
                OnPropertyChanged();
            }
        }
    }

    public AppState()
    {
        _dispatcherQueue = DispatcherQueue.GetForCurrentThread();
        _session = new Session();
        _session.SetCallback(new SessionCallbackImpl(this, _dispatcherQueue));

        // Apply saved token (don't throw if it fails)
        try
        {
            if (!string.IsNullOrEmpty(ApiToken))
            {
                _session.SetCiderToken(ApiToken);
            }
        }
        catch
        {
            // Ignore - will be handled when checking connection
        }
    }

    /// <summary>
    /// Called when the main view appears.
    /// </summary>
    public async Task OnAppearAsync()
    {
        if (_hasAppeared) return;
        _hasAppeared = true;

        await CheckCiderConnectionAsync(showError: false);
    }

    // Settings methods

    public void UpdateApiToken(string token)
    {
        ApiToken = token;
        _session.SetCiderToken(string.IsNullOrEmpty(token) ? null : token);
        ConnectionError = null;
    }

    // Connection methods

    // Everything that touches properties runs on the UI thread; only the calls
    // into the core, which can block, run in the background.

    public async Task CheckCiderConnectionAsync(bool showError = true)
    {
        IsCheckingConnection = true;
        ConnectionError = null;
        // Keep the progress ring visible for a moment
        var minimum = Task.Delay(200);
        string? error = null;

        try
        {
            await Task.Run(() => _session.CheckCiderConnection());
        }
        catch (Exception ex)
        {
            error = Describe(ex);
        }
        await minimum;

        CiderConnected = error == null;
        if (error == null)
        {
            CiderDisconnected = false;
            _consecutiveFailures = 0;
            StartPolling();
        }
        else
        {
            if (showError) ConnectionError = error;
            // In a room, keep trying: Cider may just be restarting
            if (!IsInRoom) StopPolling();
        }
        IsCheckingConnection = false;
    }

    /// <summary>
    /// Get a token through Cider's own approval prompt (Cider 4).
    /// </summary>
    public async Task RequestCiderAccessAsync()
    {
        if (IsRequestingAccess) return;
        IsRequestingAccess = true;
        ConnectionError = null;
        try
        {
            ApiToken = await Task.Run(() => _session.RequestCiderToken());
            await CheckCiderConnectionAsync();
        }
        catch (Exception ex)
        {
            ConnectionError = Describe(ex);
        }
        finally
        {
            IsRequestingAccess = false;
        }
    }

    private static string Describe(Exception ex) => ex switch
    {
        CoreException.CiderNotReachable => "Cider is not running or not reachable",
        CoreException.CiderApiException e => e.v1,
        CoreException.NetworkException e => e.v1,
        CoreException.NotInRoom => "Not in a room",
        CoreException.AlreadyInRoom => "Already in a room",
        CoreException.NotHost => "Only the host can do that",
        _ => ex.Message
    };

    private async Task<bool> FetchNowPlayingAsync(CancellationToken token)
    {
        CurrentPlayback? playback = null;
        try
        {
            playback = await Task.Run(() => _session.GetPlaybackState());
        }
        catch
        {
            // Counted below
        }
        if (token.IsCancellationRequested) return false;

        if (playback != null)
        {
            NowPlaying = playback.Track;
            IsPlaying = playback.IsPlaying;
            _consecutiveFailures = 0;
            CiderDisconnected = false;
            CiderConnected = true;
            return true;
        }

        _consecutiveFailures++;
        if (_consecutiveFailures >= 3)
            CiderDisconnected = true;

        if (_consecutiveFailures >= MaxConsecutiveFailures)
        {
            NowPlaying = null;
            IsPlaying = false;
        }
        return false;
    }

    private void StartPolling()
    {
        StopPolling();
        _pollingCts = new CancellationTokenSource();
        _ = PollAsync(_pollingCts.Token);
    }

    private async Task PollAsync(CancellationToken token)
    {
        try
        {
            while (!token.IsCancellationRequested)
            {
                var success = await FetchNowPlayingAsync(token);
                await Task.Delay(success ? 1500 : 3000, token);
            }
        }
        catch (OperationCanceledException)
        {
            // Stopped
        }
    }

    private void StopPolling()
    {
        _pollingCts?.Cancel();
        _pollingCts = null;
    }

    // Room management

    /// <summary>
    /// Runs room changes one after the other, in the order they were asked for.
    /// Returns what went wrong, if anything.
    /// </summary>
    private Task<Exception?> ChangeRoomAsync(Action change)
    {
        var previous = _roomChange;
        var next = Task.Run(async () =>
        {
            await previous;
            try
            {
                change();
                return null;
            }
            catch (Exception ex)
            {
                return ex;
            }
        });
        _roomChange = next;
        return next;
    }

    public async void CreateRoom()
    {
        ViewState = ViewState.Creating;
        var name = DisplayName;

        var error = await ChangeRoomAsync(() => _session.CreateRoom(name));
        if (error == null)
        {
            ViewState = ViewState.InRoom;
            IsInRoom = true;
            IsHost = true;
        }
        else
        {
            ErrorMessage = $"Failed to create room: {Describe(error)}";
            ViewState = ViewState.Home;
        }
    }

    public async void JoinRoom(string code)
    {
        ViewState = ViewState.Joining;
        JoiningProgress = JoiningProgress.Searching;
        JoiningRoomCode = code;
        RoomState = null;
        var name = DisplayName;
        var attempt = ++_joinAttempt;

        // Success is reported by callbacks (OnConnected, OnRoomStateChanged)
        var error = await ChangeRoomAsync(() => _session.JoinRoom(code, name));
        if (error != null && attempt == _joinAttempt)
        {
            ErrorMessage = $"Failed to join room: {Describe(error)}";
            ViewState = ViewState.Home;
            JoiningRoomCode = null;
        }
    }

    public void CancelJoin()
    {
        _joinAttempt++;
        ResetRoom();
        ErrorMessage = null;
        // Fails if joining has timed out, which is fine
        _ = ChangeRoomAsync(() => _session.LeaveRoom());
    }

    public void RetryJoin()
    {
        if (JoiningRoomCode != null)
        {
            JoinRoom(JoiningRoomCode);
        }
    }

    public Task LeaveRoomAsync()
    {
        ResetRoom();
        // Fails if the room has just ended, which is fine
        return ChangeRoomAsync(() => _session.LeaveRoom());
    }

    public async void TransferHost(string peerId)
    {
        var error = await ChangeRoomAsync(() => _session.TransferHost(peerId));
        if (error != null)
            ErrorMessage = $"Failed to transfer host: {Describe(error)}";
    }

    private void ResetRoom()
    {
        ViewState = ViewState.Home;
        RoomState = null;
        IsInRoom = false;
        IsHost = false;
        JoiningRoomCode = null;
        SyncStatus = null;
    }

    // Playback controls. The core reports failures through OnError.

    public void Play() => Control(_session.SyncPlay);
    public void Pause() => Control(_session.SyncPause);
    public void Next() => Control(_session.SyncNext);
    public void Previous() => Control(_session.SyncPrevious);

    private static void Control(Action command)
    {
        _ = Task.Run(() =>
        {
            try { command(); }
            catch (CoreException) { /* Reported */ }
        });
    }

    // Internal methods for callback handling

    internal void HandleRoomStateChanged(RoomState state)
    {
        // May have been sent just before we left, or before the user cancelled
        if (ViewState == ViewState.Home) return;
        if (ViewState == ViewState.Joining && state.RoomCode != JoiningRoomCode) return;

        RoomState = state;
        IsInRoom = true;
        IsHost = state.LocalPeerId == state.HostPeerId;

        if (ViewState == ViewState.Joining && JoiningProgress == JoiningProgress.Searching)
        {
            JoiningProgress = JoiningProgress.Connecting;
        }
    }

    internal void HandleTrackChanged(TrackInfo? track)
    {
        NowPlaying = track;
        // Also update roomState.CurrentTrack for UI (like macOS does)
        if (RoomState != null)
        {
            RoomState = RoomState with { CurrentTrack = track };
        }
    }

    internal void HandlePlaybackChanged(PlaybackState playback)
    {
        Playback = playback;
        // Note: Do NOT update IsPlaying here - that comes from local Cider polling only
        // Also update roomState.Playback for UI (like macOS does)
        if (RoomState != null)
        {
            RoomState = RoomState with { Playback = playback };
        }
    }

    internal void HandleRoomEnded(string reason)
    {
        if (RoomState == null) return; // We left first
        ErrorMessage = reason;
        ResetRoom();
    }

    internal void HandleError(string message)
    {
        if (message.StartsWith("Room ") && message.EndsWith(" not found"))
        {
            // Not if it is about a join that was cancelled
            if (ViewState == ViewState.Joining && message.Contains(JoiningRoomCode ?? ""))
                JoiningProgress = JoiningProgress.Timeout;
            return;
        }

        ErrorMessage = message;
    }

    internal void HandleConnected()
    {
        // The room state comes first
        if (ViewState == ViewState.Joining && RoomState != null)
        {
            ViewState = ViewState.InRoom;
            JoiningRoomCode = null;
        }
    }

    internal void HandleDisconnected()
    {
        // Answers our own LeaveRoom. The user may be joining the next room
        // already, so the state was reset when they asked to leave.
    }

    internal void HandleSyncStatus(SyncStatus status)
    {
        SyncStatus = status;
    }
}
