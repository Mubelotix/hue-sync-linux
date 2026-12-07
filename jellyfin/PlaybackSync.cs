using System.Diagnostics;
using System.Threading.Channels;
using MediaBrowser.Controller.Entities;
using MediaBrowser.Controller.Events;
using MediaBrowser.Controller.Events.Session;
using MediaBrowser.Controller.Library;
using MediaBrowser.Model.Entities;
using MediaBrowser.Model.MediaInfo;
using MediaBrowser.Model.Plugins;
using Microsoft.Extensions.Hosting;
using Microsoft.Extensions.Logging;

namespace HueSync.Jellyfin;

internal sealed class PlaybackSync(
    IMediaSourceManager sources,
    TimelineStore timelines,
    HomeAssistant lights,
    ILogger<PlaybackSync> logger) : BackgroundService,
    IEventConsumer<PlaybackStartEventArgs>,
    IEventConsumer<PlaybackProgressEventArgs>,
    IEventConsumer<PlaybackStopEventArgs>,
    IEventConsumer<SessionEndedEventArgs>
{
    internal const long CalibrationDurationTicks = 78 * TimeSpan.TicksPerSecond;
    // Matches the cuts and decoded colors of the bundled calibration video.
    private static readonly Scene[] CalibrationTimeline = Enumerable.Range(0, 20)
        .Select(index => new Scene(index * 39_000_000L, index % 2 == 0 ? [[181, 66, 77]] : [[68, 96, 182]]))
        .ToArray();
    private static readonly TimeSpan CalibrationTimeout = TimeSpan.FromSeconds(4);
    private static readonly TimeSpan ProgressTimeout = TimeSpan.FromMinutes(1);
    private static readonly TimeSpan RetryInterval = TimeSpan.FromSeconds(1);
    private readonly Lock _gate = new();
    private readonly Channel<Playback> _analysis = Channel.CreateUnbounded<Playback>(new() { SingleReader = true });
    private readonly SemaphoreSlim _scheduleChanged = new(0, 1);
    private Playback? _active;
    private CancellationTokenSource? _lightUpdate;

    public Task OnEvent(PlaybackStartEventArgs args)
    {
        var config = Plugin.Instance?.Configuration;
        if (config?.Enabled != true || args.Item is not Video video || args.Session is null
            || !string.IsNullOrEmpty(args.Session.PlayState?.LiveStreamId)
            || (!string.IsNullOrWhiteSpace(config.DeviceId) && !string.Equals(config.DeviceId.Trim(), args.DeviceId, StringComparison.Ordinal)))
        {
            return Task.CompletedTask;
        }

        lock (_gate)
        {
            if (_active is { } current && (current.SessionId != args.Session.Id || current.Matches(args)))
            {
                return Task.CompletedTask;
            }

            try
            {
                var playback = new Playback(video, args, LightSettings.Read(config));
                _lightUpdate?.Cancel();
                _active = playback;
                _analysis.Writer.TryWrite(playback);
                WakeScheduler();
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or InvalidDataException)
            {
                logger.LogWarning(ex, "Hue Sync configuration is incomplete");
            }
        }

        return Task.CompletedTask;
    }

    public Task OnEvent(PlaybackProgressEventArgs args)
    {
        // Jellyfin also issues synthetic progress events; only client reports can correct the playback clock.
        if (args.IsAutomated)
        {
            return Task.CompletedTask;
        }

        lock (_gate)
        {
            if (_active is { } current && current.Matches(args))
            {
                var now = Stopwatch.GetTimestamp();
                var clock = current.Clock;
                var estimated = clock.PositionAt(now);
                var position = args.PlaybackPositionTicks is >= 0 ? args.PlaybackPositionTicks.Value : estimated;
                var seek = clock.Report(position, args.IsPaused, now);
                if (current.Calibration is null && (args.IsPaused || seek))
                {
                    _lightUpdate?.Cancel();
                }

                WakeScheduler();
            }
        }

        return Task.CompletedTask;
    }

    internal PlaybackLights? GetPlaybackLights(Guid userId, string? deviceId)
    {
        lock (_gate)
        {
            return _active is { } playback && playback.IsOwnedBy(userId, deviceId) ? playback.GetLights() : null;
        }
    }

    internal PlaybackLights? SetPlaybackLights(Guid userId, string? deviceId, PlaybackLightSelection selection)
    {
        lock (_gate)
        {
            if (_active is not { } playback || playback.ControlsId != selection.PlaybackId
                || !playback.IsOwnedBy(userId, deviceId))
            {
                return null;
            }

            var bulbs = selection.SelectedBulbs.ToHashSet(StringComparer.Ordinal);
            if (!bulbs.IsSubsetOf(playback.Settings.Entities))
            {
                return null;
            }

            if (playback.SyncEnabled != selection.Enabled || !bulbs.SetEquals(playback.SelectedBulbs))
            {
                playback.BulbsToRefresh.UnionWith(playback.SyncEnabled ? bulbs.Except(playback.SelectedBulbs) : bulbs);
                playback.SyncEnabled = selection.Enabled;
                playback.SelectedBulbs = bulbs;
                playback.Clock.LastSceneIndex = -1;
                if (!selection.Enabled || bulbs.Count == 0)
                {
                    playback.Calibration = null;
                }
                else if (playback.Calibration is { } calibration)
                {
                    calibration.LastSceneIndex = -1;
                }

                _lightUpdate?.Cancel();
                WakeScheduler();
            }

            return playback.GetLights();
        }
    }

    internal bool ReportCalibration(Guid userId, string? deviceId, Guid calibrationId, CalibrationProgress progress)
    {
        lock (_gate)
        {
            if (Plugin.Instance?.Configuration.Enabled != true || _active is not { SyncEnabled: true, SelectedBulbs.Count: > 0 } playback
                || !playback.IsOwnedBy(userId, deviceId))
            {
                return false;
            }

            if (playback.Calibration is not null && playback.CalibrationId != calibrationId)
            {
                return false;
            }

            if (playback.Calibration is null)
            {
                playback.CalibrationId = calibrationId;
                playback.Calibration = new LightClock(0, true)
                {
                    Timeline = CalibrationTimeline,
                    Duration = CalibrationDurationTicks,
                };
                playback.Clock.LastSceneIndex = -1;
                _lightUpdate?.Cancel();
            }

            var seek = playback.Calibration.Report(progress.PositionTicks, progress.Paused, Stopwatch.GetTimestamp());
            playback.CalibrationLead = progress.LeadMilliseconds;
            if (progress.Paused || seek)
            {
                _lightUpdate?.Cancel();
            }

            WakeScheduler();
            return true;
        }
    }

    internal void EndCalibration(Guid userId, string? deviceId, Guid calibrationId)
    {
        lock (_gate)
        {
            if (_active is { Calibration: not null } playback && playback.CalibrationId == calibrationId
                && playback.IsOwnedBy(userId, deviceId))
            {
                playback.Calibration = null;
                _lightUpdate?.Cancel();
                WakeScheduler();
            }
        }
    }

    public Task OnEvent(PlaybackStopEventArgs args)
    {
        lock (_gate)
        {
            if (_active?.Matches(args) == true)
            {
                ClearPlayback();
            }
        }

        return Task.CompletedTask;
    }

    public Task OnEvent(SessionEndedEventArgs args)
    {
        lock (_gate)
        {
            if (_active?.SessionId == args.Argument.Id)
            {
                ClearPlayback();
            }
        }

        return Task.CompletedTask;
    }

    private void ClearPlayback()
    {
        _active = null;
        _lightUpdate?.Cancel();
        WakeScheduler();
    }

    // Called with _gate held. Multiple changes only require one new deadline calculation.
    private void WakeScheduler()
    {
        if (_scheduleChanged.CurrentCount == 0)
        {
            _scheduleChanged.Release();
        }
    }

    protected override async Task ExecuteAsync(CancellationToken stoppingToken)
    {
        var plugin = Plugin.Instance!;
        plugin.ConfigurationChanged += OnConfigurationChanged;
        try
        {
            await Task.WhenAll(AnalyzeAsync(stoppingToken), UpdateLightsAsync(stoppingToken));
        }
        finally
        {
            plugin.ConfigurationChanged -= OnConfigurationChanged;
        }
    }

    private void OnConfigurationChanged(object? sender, BasePluginConfiguration configuration)
    {
        lock (_gate)
        {
            if (configuration is PluginConfiguration { Enabled: false })
            {
                ClearPlayback();
            }
            else
            {
                WakeScheduler();
            }
        }
    }

    private async Task AnalyzeAsync(CancellationToken stoppingToken)
    {
        await foreach (var playback in _analysis.Reader.ReadAllAsync(stoppingToken))
        {
            try
            {
                var source = sources.GetStaticMediaSources(playback.Video, enablePathSubstitution: false)
                    .FirstOrDefault(source => string.Equals(source.Id, playback.MediaSourceId, StringComparison.OrdinalIgnoreCase));
                if (source is not { Protocol: MediaProtocol.File, IsRemote: false, VideoType: VideoType.VideoFile, VideoStream.Index: >= 0 }
                    || !Path.IsPathFullyQualified(source.Path) || !File.Exists(source.Path))
                {
                    logger.LogDebug("Hue Sync skipped a source that is not a local video file");
                    RemoveFailedPlayback(playback);
                    continue;
                }

                // Finish and cache the entire file even if the viewer stopped watching while it was decoding.
                var timeline = await timelines.LoadOrAnalyzeAsync(source.Path, source.VideoStream.Index, stoppingToken);
                lock (_gate)
                {
                    playback.Clock.Duration = source.RunTimeTicks;
                    playback.Clock.Timeline = timeline;
                    if (ReferenceEquals(_active, playback))
                    {
                        WakeScheduler();
                    }
                }
            }
            catch (Exception ex) when (!stoppingToken.IsCancellationRequested)
            {
                logger.LogWarning(ex, "Hue Sync could not analyze {Item}", playback.Video.Name);
                RemoveFailedPlayback(playback);
            }
        }
    }

    private void RemoveFailedPlayback(Playback playback)
    {
        lock (_gate)
        {
            if (ReferenceEquals(_active, playback))
            {
                ClearPlayback();
            }
        }
    }

    private async Task UpdateLightsAsync(CancellationToken stoppingToken)
    {
        while (!stoppingToken.IsCancellationRequested)
        {
            Playback? playback = null;
            Scene? scene = null;
            IReadOnlySet<string>? bulbs = null;
            CancellationTokenSource? update = null;
            var delay = Timeout.InfiniteTimeSpan;
            lock (_gate)
            {
                _scheduleChanged.Wait(0);
                if (Plugin.Instance?.Configuration is { Enabled: true } config
                    && _active is { SyncEnabled: true, SelectedBulbs.Count: > 0 } current)
                {
                    // The bulbs may have been changed outside Hue Sync while they were deselected or sync was off.
                    foreach (var bulb in current.BulbsToRefresh)
                    {
                        current.Delivered.Remove(bulb);
                    }
                    current.BulbsToRefresh.Clear();

                    var now = Stopwatch.GetTimestamp();
                    var calibration = current.Calibration;
                    var remaining = calibration is null ? Timeout.InfiniteTimeSpan
                        : CalibrationTimeout - Stopwatch.GetElapsedTime(calibration.ReportedAt, now);
                    if (calibration is not null && remaining <= TimeSpan.Zero)
                    {
                        current.Calibration = calibration = null;
                    }

                    var clock = calibration ?? current.Clock;
                    if (clock is { Paused: false, Timeline: { } timeline })
                    {
                        var lead = calibration is null ? config.LightLeadMilliseconds : current.CalibrationLead;
                        var freshness = calibration is null ? ProgressTimeout : CalibrationTimeout;
                        var (sceneIndex, wait) = NextLightUpdate(current, clock, timeline, lead, freshness, now);
                        delay = wait;
                        if (sceneIndex is { } index)
                        {
                            clock.LastSceneIndex = index;
                            playback = current;
                            scene = timeline[index];
                            bulbs = current.SelectedBulbs;
                            update = CancellationTokenSource.CreateLinkedTokenSource(stoppingToken);
                            _lightUpdate = update;
                        }
                    }

                    if (calibration is not null && (delay == Timeout.InfiniteTimeSpan || remaining < delay))
                    {
                        delay = TimeSpan.FromMilliseconds(Math.Ceiling(remaining.TotalMilliseconds));
                    }
                }
            }

            if (update is null)
            {
                await _scheduleChanged.WaitAsync(delay, stoppingToken);
                continue;
            }

            try
            {
                await ApplySceneAsync(playback!, scene!, bulbs!, update.Token);
            }
            finally
            {
                lock (_gate)
                {
                    _lightUpdate = null;
                    update.Dispose();
                }
            }
        }
    }

    private static (int? SceneIndex, TimeSpan Wait) NextLightUpdate(Playback playback, LightClock clock, Scene[] timeline,
        int leadMilliseconds, TimeSpan freshness, long now)
    {
        var position = clock.PositionAt(now);
        var validFor = freshness.Ticks - Stopwatch.GetElapsedTime(clock.ReportedAt, now).Ticks;
        var lastPosition = clock.Duration is > 0 ? clock.Duration.Value - 1 : long.MaxValue;
        if (validFor <= 0 || position > lastPosition)
        {
            return (null, Timeout.InfiniteTimeSpan);
        }

        var lead = Math.Clamp(leadMilliseconds, -PluginConfiguration.MaxLightLeadMilliseconds, PluginConfiguration.MaxLightLeadMilliseconds)
            * TimeSpan.TicksPerMillisecond;
        var lookAhead = position + Math.Clamp(lead, -position, lastPosition - position);
        // A clock correction after we sent a scene early must not flash the preceding color.
        var index = Math.Max(clock.LastSceneIndex, SceneIndexAt(timeline, lookAhead));
        var retryIn = playback.Delivered
            .Where(delivery => !delivery.Value.Success && playback.SelectedBulbs.Contains(delivery.Key))
            .Select(delivery => delivery.Value.AttemptedAt is { } attempted
                ? RetryInterval.Ticks - Stopwatch.GetElapsedTime(attempted, now).Ticks
                : 0)
            .DefaultIfEmpty(long.MaxValue)
            .Min();
        if (index != clock.LastSceneIndex || retryIn <= 0)
        {
            return (index, TimeSpan.Zero);
        }

        var nextSceneIn = long.MaxValue;
        if (index + 1 < timeline.Length && timeline[index + 1].PositionTicks <= lastPosition)
        {
            var nextPosition = timeline[index + 1].PositionTicks;
            var deadline = nextPosition - Math.Max(lead, nextPosition - long.MaxValue);
            nextSceneIn = deadline - position;
        }
        var nextAction = Math.Min(nextSceneIn, retryIn);
        if (nextAction >= validFor || nextAction > lastPosition - position)
        {
            return (null, Timeout.InfiniteTimeSpan);
        }

        // Round up: the wait takes whole milliseconds and must not fire early.
        return (null, TimeSpan.FromMilliseconds(Math.Ceiling((double)nextAction / TimeSpan.TicksPerMillisecond)));
    }

    private async Task ApplySceneAsync(Playback playback, Scene scene, IReadOnlySet<string> bulbs, CancellationToken cancellationToken)
    {
        var now = Stopwatch.GetTimestamp();
        var updates = new List<Task<(string Entity, Rgb Color, bool Success)>>();
        for (var index = 0; index < playback.Settings.Entities.Length; index++)
        {
            var entity = playback.Settings.Entities[index];
            if (!bulbs.Contains(entity))
            {
                continue;
            }

            var rgb = scene.Colors[index % scene.Colors.Length];
            var color = new Rgb(rgb[0], rgb[1], rgb[2]);
            if (playback.Delivered.TryGetValue(entity, out var previous) && previous.Color == color
                && (previous.Success || (previous.AttemptedAt is { } attempted && Stopwatch.GetElapsedTime(attempted, now) < RetryInterval)))
            {
                continue;
            }

            updates.Add(SendAsync(entity, color));
        }

        foreach (var result in await Task.WhenAll(updates))
        {
            // After a canceled request, its final state is unknown: allow the next active scene to overwrite it.
            playback.Delivered[result.Entity] = (result.Color, result.Success, cancellationToken.IsCancellationRequested ? null : now);
        }

        async Task<(string Entity, Rgb Color, bool Success)> SendAsync(string entity, Rgb color)
        {
            try
            {
                await lights.SetLightAsync(playback.Settings, entity, color, cancellationToken);
                return (entity, color, true);
            }
            catch (OperationCanceledException) when (cancellationToken.IsCancellationRequested)
            {
                return (entity, color, false);
            }
            catch (Exception ex) when (ex is HttpRequestException or OperationCanceledException)
            {
                logger.LogWarning(ex, "Hue Sync could not update {Entity}", entity);
                return (entity, color, false);
            }
        }
    }

    private static int SceneIndexAt(Scene[] timeline, long ticks)
    {
        var first = 0;
        var end = timeline.Length;
        while (first + 1 < end)
        {
            var middle = first + ((end - first) / 2);
            if (timeline[middle].PositionTicks <= ticks)
            {
                first = middle;
            }
            else
            {
                end = middle;
            }
        }

        return first;
    }

    private sealed class Playback(Video video, PlaybackStartEventArgs args, LightSettings settings)
    {
        public Video Video { get; } = video;
        public string SessionId { get; } = args.Session.Id;
        public string? PlaySessionId { get; } = args.PlaySessionId;
        public string MediaSourceId { get; } = string.IsNullOrEmpty(args.MediaSourceId) ? video.Id.ToString("N") : args.MediaSourceId;
        public LightSettings Settings { get; } = settings;
        public Guid ControlsId { get; } = Guid.NewGuid();
        public bool SyncEnabled { get; set; } = true;
        public IReadOnlySet<string> SelectedBulbs { get; set; } = settings.Entities.ToHashSet(StringComparer.Ordinal);
        public HashSet<string> BulbsToRefresh { get; } = new(StringComparer.Ordinal);
        public LightClock Clock { get; } = new(Math.Max(0, args.PlaybackPositionTicks ?? 0), args.Session.PlayState?.IsPaused == true);
        public LightClock? Calibration { get; set; }
        public Guid CalibrationId { get; set; }
        public int CalibrationLead { get; set; }
        public Dictionary<string, (Rgb Color, bool Success, long? AttemptedAt)> Delivered { get; } = new();
        private readonly Guid _userId = args.Session.UserId;
        private readonly string _deviceId = args.Session.DeviceId;

        public PlaybackLights GetLights() => new(ControlsId, SyncEnabled, Settings.Entities,
            Settings.Entities.Where(SelectedBulbs.Contains).ToArray());

        public bool IsOwnedBy(Guid userId, string? deviceId) => userId == _userId && !string.IsNullOrEmpty(deviceId)
            && string.Equals(deviceId, _deviceId, StringComparison.Ordinal);

        public bool Matches(PlaybackProgressEventArgs args) => SessionId == args.Session?.Id
            && (args.Item is null || Video.Id == args.Item.Id)
            && (string.IsNullOrEmpty(args.MediaSourceId) || string.Equals(MediaSourceId, args.MediaSourceId, StringComparison.OrdinalIgnoreCase))
            && (string.IsNullOrEmpty(PlaySessionId) || string.IsNullOrEmpty(args.PlaySessionId) || PlaySessionId == args.PlaySessionId);
    }

    private sealed class LightClock(long position, bool paused)
    {
        private long Position { get; set; } = position;
        public long ReportedAt { get; private set; } = Stopwatch.GetTimestamp();
        public bool Paused { get; private set; } = paused;
        public long? Duration { get; set; }
        public Scene[]? Timeline { get; set; }
        public int LastSceneIndex { get; set; } = -1;

        public long PositionAt(long now) => Paused
            ? Position
            : Position + Math.Min(long.MaxValue - Position, Stopwatch.GetElapsedTime(ReportedAt, now).Ticks);

        public bool Report(long position, bool paused, long now)
        {
            var seek = position < Position || Math.Abs(position - PositionAt(now)) > TimeSpan.TicksPerSecond;
            if (seek)
            {
                LastSceneIndex = -1;
            }

            Position = position;
            Paused = paused;
            ReportedAt = now;
            return seek;
        }
    }
}
