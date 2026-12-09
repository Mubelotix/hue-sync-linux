using System.Diagnostics;
using System.Threading.Channels;
using MediaBrowser.Controller;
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
    IDisplayPreferencesManager preferences,
    TimelineStore timelines,
    HomeAssistant lights,
    ILogger<PlaybackSync> logger) : BackgroundService,
    IEventConsumer<PlaybackStartEventArgs>,
    IEventConsumer<PlaybackProgressEventArgs>,
    IEventConsumer<PlaybackStopEventArgs>,
    IEventConsumer<SessionEndedEventArgs>
{
    internal const long CalibrationDurationTicks = 78 * TimeSpan.TicksPerSecond;
    // Use a dedicated preference namespace shared by all videos for a user.
    private const string PreferencesClient = "HomeAssistant Lights";
    private const string SyncEnabledPreference = "syncEnabled";
    // Matches the cuts and decoded colors of the bundled calibration video.
    private static readonly Scene[] CalibrationTimeline = Enumerable.Range(0, 20)
        .Select(index => new Scene(index * 39_000_000L, index % 2 == 0 ? [[181, 66, 77]] : [[68, 96, 182]]))
        .ToArray();
    private static readonly TimeSpan CalibrationTimeout = TimeSpan.FromSeconds(4);
    private static readonly TimeSpan ProgressTimeout = TimeSpan.FromMinutes(1);
    private static readonly TimeSpan RetryInterval = TimeSpan.FromSeconds(1);
    private readonly Lock _gate = new();
    private readonly Channel<VideoAnalysis> _lookups = Channel.CreateUnbounded<VideoAnalysis>(new() { SingleReader = true });
    private readonly Channel<AnalysisJob> _analysis = Channel.CreateUnbounded<AnalysisJob>(new() { SingleReader = true });
    private readonly Dictionary<(Guid Video, string Source), VideoAnalysis> _pendingAnalysis = new();
    private long _nextQueueOrder;
    private readonly SemaphoreSlim _scheduleChanged = new(0, 1);
    private Playback? _active;
    private readonly Dictionary<string, LightUpdate> _lightUpdates = new(StringComparer.Ordinal);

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
                var settings = LightSettings.Read(config);
                var syncEnabled = preferences.ListCustomItemDisplayPreferences(args.Session.UserId, Guid.Empty, PreferencesClient)
                    .GetValueOrDefault(SyncEnabledPreference) != "false";
                var sourceId = string.IsNullOrEmpty(args.MediaSourceId) ? video.Id.ToString("N") : args.MediaSourceId;
                var key = (video.Id, sourceId.ToUpperInvariant());
                if (!_pendingAnalysis.TryGetValue(key, out var analysis))
                {
                    analysis = new VideoAnalysis(video, sourceId, key);
                    _pendingAnalysis.Add(key, analysis);
                    _lookups.Writer.TryWrite(analysis);
                }

                CancelLightUpdates();
                _active = new Playback(analysis, args, settings, syncEnabled);
                WakeScheduler();
            }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or InvalidDataException)
            {
                logger.LogWarning(ex, "HomeAssistant Lights configuration is incomplete");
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
                    CancelLightUpdates();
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
            return _active is { } playback && playback.IsOwnedBy(userId, deviceId) ? GetLights(playback) : null;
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

            var syncChanged = playback.SyncEnabled != selection.Enabled;
            if (syncChanged)
            {
                // Save before changing playback so a failed write leaves both states unchanged.
                preferences.SetCustomItemDisplayPreferences(userId, Guid.Empty, PreferencesClient,
                    selection.Enabled ? new() : new() { [SyncEnabledPreference] = "false" });
            }

            if (syncChanged || !bulbs.SetEquals(playback.SelectedBulbs))
            {
                playback.BulbsToRefresh.UnionWith(playback.SyncEnabled ? bulbs.Except(playback.SelectedBulbs) : bulbs);
                playback.SyncEnabled = selection.Enabled;
                playback.SelectedBulbs = bulbs;
                playback.Clock.SceneIndices.Clear();
                if (!selection.Enabled || playback.Calibration is not null && !bulbs.Contains(playback.CalibrationEntity))
                {
                    playback.Calibration = null;
                }

                CancelLightUpdates();
                WakeScheduler();
            }

            return GetLights(playback);
        }
    }

    private PlaybackLights GetLights(Playback playback)
    {
        // The current decode is not waiting in the queue.
        var queuePosition = playback.Analysis.QueueOrder is { } order
            ? 1 + _pendingAnalysis.Values.Count(analysis => analysis.QueueOrder is { } queued && queued < order)
            : (int?)null;
        return playback.GetLights(queuePosition);
    }

    internal bool ReportCalibration(Guid userId, string? deviceId, Guid calibrationId, CalibrationProgress progress)
    {
        lock (_gate)
        {
            if (Plugin.Instance?.Configuration.Enabled != true || _active is not { SyncEnabled: true, SelectedBulbs.Count: > 0 } playback
                || !playback.IsOwnedBy(userId, deviceId) || !playback.SelectedBulbs.Contains(progress.EntityId))
            {
                return false;
            }

            if (playback.Calibration is not null
                && (playback.CalibrationId != calibrationId || playback.CalibrationEntity != progress.EntityId))
            {
                return false;
            }

            if (playback.Calibration is null)
            {
                playback.CalibrationId = calibrationId;
                playback.CalibrationEntity = progress.EntityId;
                playback.Calibration = new LightClock(0, true)
                {
                    Timeline = CalibrationTimeline,
                    Duration = CalibrationDurationTicks,
                };
                playback.Clock.SceneIndices.Clear();
                CancelLightUpdates();
            }

            var seek = playback.Calibration.Report(progress.PositionTicks, progress.Paused, Stopwatch.GetTimestamp());
            if (playback.CalibrationLead != progress.LeadMilliseconds)
            {
                // A deliberate adjustment may put the test back before a cut we already previewed.
                playback.CalibrationLead = progress.LeadMilliseconds;
                playback.Calibration.SceneIndices.Clear();
            }
            if (progress.Paused || seek)
            {
                CancelLightUpdates();
            }

            WakeScheduler();
            return true;
        }
    }

    internal string? GetCalibrationEntity(Guid userId, string? deviceId, Guid calibrationId)
    {
        lock (_gate)
        {
            return _active is { Calibration: { } clock } playback && playback.CalibrationId == calibrationId
                && playback.IsOwnedBy(userId, deviceId) && Stopwatch.GetElapsedTime(clock.ReportedAt) < CalibrationTimeout
                ? playback.CalibrationEntity
                : null;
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
                CancelLightUpdates();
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
        CancelLightUpdates();
        WakeScheduler();
    }

    // Called with _gate held. Each bulb has at most one command in flight.
    private void CancelLightUpdates()
    {
        foreach (var update in _lightUpdates.Values.ToArray())
        {
            update.Cancellation.Cancel();
        }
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
            await Task.WhenAll(LookUpTimelinesAsync(stoppingToken), AnalyzeAsync(stoppingToken), UpdateLightsAsync(stoppingToken));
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

    private async Task LookUpTimelinesAsync(CancellationToken stoppingToken)
    {
        await foreach (var analysis in _lookups.Reader.ReadAllAsync(stoppingToken))
        {
            try
            {
                var source = sources.GetStaticMediaSources(analysis.Video, enablePathSubstitution: false)
                    .FirstOrDefault(source => string.Equals(source.Id, analysis.MediaSourceId, StringComparison.OrdinalIgnoreCase));
                if (source is not { Protocol: MediaProtocol.File, IsRemote: false, VideoType: VideoType.VideoFile, VideoStream.Index: >= 0 }
                    || !Path.IsPathFullyQualified(source.Path) || !File.Exists(source.Path))
                {
                    logger.LogDebug("HomeAssistant Lights skipped a source that is not a local video file");
                    CompleteAnalysis(analysis, null, null);
                    continue;
                }

                // Cached videos must not wait behind a decode already running for another video.
                if (await timelines.TryLoadAsync(source.Path, source.VideoStream.Index, stoppingToken) is { } timeline)
                {
                    CompleteAnalysis(analysis, timeline, source.RunTimeTicks);
                }
                else
                {
                    lock (_gate)
                    {
                        analysis.QueueOrder = _nextQueueOrder++;
                    }
                    _analysis.Writer.TryWrite(new AnalysisJob(analysis, source.Path, source.VideoStream.Index, source.RunTimeTicks));
                }
            }
            catch (Exception ex) when (!stoppingToken.IsCancellationRequested)
            {
                logger.LogWarning(ex, "HomeAssistant Lights could not load a timeline for {Item}", analysis.Video.Name);
                CompleteAnalysis(analysis, null, null);
            }
        }
    }

    private async Task AnalyzeAsync(CancellationToken stoppingToken)
    {
        await foreach (var job in _analysis.Reader.ReadAllAsync(stoppingToken))
        {
            var analysis = job.Analysis;
            lock (_gate)
            {
                analysis.QueueOrder = null;
            }
            try
            {
                // Finish and cache the entire file even if the viewer stopped watching while it was decoding.
                var timeline = await timelines.LoadOrAnalyzeAsync(job.Path, job.StreamIndex, job.Duration,
                    percent =>
                    {
                        lock (_gate)
                        {
                            analysis.Percent = percent;
                        }
                    }, stoppingToken);
                CompleteAnalysis(analysis, timeline, job.Duration);
            }
            catch (Exception ex) when (!stoppingToken.IsCancellationRequested)
            {
                logger.LogWarning(ex, "HomeAssistant Lights could not analyze {Item}", analysis.Video.Name);
                CompleteAnalysis(analysis, null, null);
            }
        }
    }

    private void CompleteAnalysis(VideoAnalysis analysis, Scene[]? timeline, long? duration)
    {
        lock (_gate)
        {
            _pendingAnalysis.Remove(analysis.Key);
            if (_active is { } playback && ReferenceEquals(playback.Analysis, analysis))
            {
                if (timeline is null)
                {
                    ClearPlayback();
                }
                else
                {
                    playback.Clock.Duration = duration;
                    playback.Clock.Timeline = timeline;
                    WakeScheduler();
                }
            }
        }
    }

    private async Task UpdateLightsAsync(CancellationToken stoppingToken)
    {
        var ready = new List<LightUpdate>();
        try
        {
            while (!stoppingToken.IsCancellationRequested)
            {
                var delay = Timeout.InfiniteTimeSpan;
                lock (_gate)
                {
                    _scheduleChanged.Wait(0);
                    if (Plugin.Instance?.Configuration is { Enabled: true } config
                        && _active is { SyncEnabled: true, SelectedBulbs.Count: > 0 } playback)
                    {
                        delay = ScheduleLights(playback, config, ready, stoppingToken);
                    }
                }

                // A slow Home Assistant response for one bulb must not delay another bulb's deadline.
                foreach (var update in ready)
                {
                    update.Completion = SendLightAsync(update);
                }
                ready.Clear();

                await _scheduleChanged.WaitAsync(delay, stoppingToken);
            }
        }
        finally
        {
            Task[] pending;
            lock (_gate)
            {
                pending = _lightUpdates.Values.Select(update => update.Completion).ToArray();
            }
            await Task.WhenAll(pending);
        }
    }

    private TimeSpan ScheduleLights(Playback playback, PluginConfiguration config, List<LightUpdate> ready, CancellationToken stoppingToken)
    {
        var now = Stopwatch.GetTimestamp();
        var calibration = playback.Calibration;
        if (calibration is not null && Stopwatch.GetElapsedTime(calibration.ReportedAt, now) >= CalibrationTimeout)
        {
            playback.Calibration = calibration = null;
        }

        var clock = calibration ?? playback.Clock;
        var freshness = calibration is null ? ProgressTimeout : CalibrationTimeout;
        var validFor = freshness.Ticks - Stopwatch.GetElapsedTime(clock.ReportedAt, now).Ticks;
        var nextAction = calibration is null ? long.MaxValue : validFor;
        var position = clock.PositionAt(now);
        var lastPosition = clock.Duration is > 0 ? clock.Duration.Value - 1 : long.MaxValue;
        if (clock is not { Paused: false, Timeline: { } timeline } || validFor <= 0 || position > lastPosition)
        {
            return ToDelay(nextAction);
        }

        for (var index = 0; index < playback.Settings.Entities.Length; index++)
        {
            var entity = playback.Settings.Entities[index];
            if (!playback.SelectedBulbs.Contains(entity) || _lightUpdates.ContainsKey(entity)
                || (calibration is not null && entity != playback.CalibrationEntity))
            {
                continue;
            }

            // Only clear a bulb's cached delivery once its last outstanding command has finished.
            if (playback.BulbsToRefresh.Remove(entity))
            {
                playback.Delivered.Remove(entity);
            }

            var leadMilliseconds = calibration is null ? config.LeadFor(entity) : playback.CalibrationLead;
            var lead = Math.Clamp(leadMilliseconds, -PluginConfiguration.MaxLightLeadMilliseconds, PluginConfiguration.MaxLightLeadMilliseconds)
                * TimeSpan.TicksPerMillisecond;
            var lookAhead = position + Math.Clamp(lead, -position, lastPosition - position);
            // A clock correction after an early command must not flash this bulb's preceding color.
            var sceneIndex = Math.Max(clock.SceneIndices.GetValueOrDefault(entity), SceneIndexAt(timeline, lookAhead));
            clock.SceneIndices[entity] = sceneIndex;
            var colors = timeline[sceneIndex].Colors;
            var rgb = colors[index % colors.Length];
            var color = new Rgb(rgb[0], rgb[1], rgb[2]);
            var retryIn = RetryAfter(playback, entity, color, now);
            if (retryIn <= 0)
            {
                var update = new LightUpdate(playback, entity, color, now, CancellationTokenSource.CreateLinkedTokenSource(stoppingToken));
                _lightUpdates.Add(entity, update);
                ready.Add(update);
                continue;
            }

            var nextSceneIn = long.MaxValue;
            if (sceneIndex + 1 < timeline.Length && timeline[sceneIndex + 1].PositionTicks <= lastPosition)
            {
                var nextPosition = timeline[sceneIndex + 1].PositionTicks;
                var deadline = nextPosition - Math.Max(lead, nextPosition - long.MaxValue);
                nextSceneIn = deadline - position;
            }

            var next = Math.Min(nextSceneIn, retryIn);
            if (next < validFor && next <= lastPosition - position)
            {
                nextAction = Math.Min(nextAction, next);
            }
        }

        return ToDelay(nextAction);
    }

    private static long RetryAfter(Playback playback, string entity, Rgb color, long now)
    {
        if (!playback.Delivered.TryGetValue(entity, out var previous) || previous.Color != color)
        {
            return 0;
        }

        if (previous.Success)
        {
            return long.MaxValue;
        }

        return previous.AttemptedAt is { } attempted ? RetryInterval.Ticks - Stopwatch.GetElapsedTime(attempted, now).Ticks : 0;
    }

    // The timer takes whole milliseconds; round up so we do not send before the deadline.
    private static TimeSpan ToDelay(long ticks) => ticks == long.MaxValue ? Timeout.InfiniteTimeSpan
        : TimeSpan.FromMilliseconds(Math.Ceiling((double)ticks / TimeSpan.TicksPerMillisecond));

    private async Task SendLightAsync(LightUpdate update)
    {
        var success = false;
        try
        {
            await lights.SetLightAsync(update.Playback.Settings, update.Entity, update.Color, update.Cancellation.Token);
            success = true;
        }
        catch (OperationCanceledException) when (update.Cancellation.IsCancellationRequested)
        {
        }
        catch (Exception ex) when (ex is HttpRequestException or OperationCanceledException)
        {
            logger.LogWarning(ex, "HomeAssistant Lights could not update {Entity}", update.Entity);
        }
        finally
        {
            lock (_gate)
            {
                // An accepted command can finish despite cancellation, so allow a subsequent update to overwrite it.
                var canceled = update.Cancellation.IsCancellationRequested;
                update.Playback.Delivered[update.Entity] = (update.Color, success && !canceled, canceled ? null : update.AttemptedAt);
                _lightUpdates.Remove(update.Entity);
                update.Cancellation.Dispose();
                WakeScheduler();
            }
        }
    }

    private sealed record LightUpdate(Playback Playback, string Entity, Rgb Color, long AttemptedAt, CancellationTokenSource Cancellation)
    {
        public Task Completion { get; set; } = Task.CompletedTask;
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

    private sealed record AnalysisJob(VideoAnalysis Analysis, string Path, int StreamIndex, long? Duration);

    private sealed record VideoAnalysis(Video Video, string MediaSourceId, (Guid Video, string Source) Key)
    {
        public long? QueueOrder { get; set; }
        public int? Percent { get; set; }
    }

    private sealed class Playback(VideoAnalysis analysis, PlaybackStartEventArgs args, LightSettings settings, bool syncEnabled)
    {
        public VideoAnalysis Analysis { get; } = analysis;
        public string SessionId { get; } = args.Session.Id;
        public string? PlaySessionId { get; } = args.PlaySessionId;
        public LightSettings Settings { get; } = settings;
        public Guid ControlsId { get; } = Guid.NewGuid();
        public bool SyncEnabled { get; set; } = syncEnabled;
        public IReadOnlySet<string> SelectedBulbs { get; set; } = settings.Entities.ToHashSet(StringComparer.Ordinal);
        public HashSet<string> BulbsToRefresh { get; } = new(StringComparer.Ordinal);
        public LightClock Clock { get; } = new(Math.Max(0, args.PlaybackPositionTicks ?? 0), args.Session.PlayState?.IsPaused == true);
        public LightClock? Calibration { get; set; }
        public Guid CalibrationId { get; set; }
        public string CalibrationEntity { get; set; } = "";
        public int CalibrationLead { get; set; }
        public Dictionary<string, (Rgb Color, bool Success, long? AttemptedAt)> Delivered { get; } = new();
        private readonly Guid _userId = args.Session.UserId;
        private readonly string _deviceId = args.Session.DeviceId;

        public PlaybackLights GetLights(int? queuePosition) => new(ControlsId, SyncEnabled, Settings.Entities,
            Settings.Entities.Where(SelectedBulbs.Contains).ToArray(), Clock.Timeline is null, queuePosition, Analysis.Percent);

        public bool IsOwnedBy(Guid userId, string? deviceId) => userId == _userId && !string.IsNullOrEmpty(deviceId)
            && string.Equals(deviceId, _deviceId, StringComparison.Ordinal);

        public bool Matches(PlaybackProgressEventArgs args) => SessionId == args.Session?.Id
            && (args.Item is null || Analysis.Video.Id == args.Item.Id)
            && (string.IsNullOrEmpty(args.MediaSourceId) || string.Equals(Analysis.MediaSourceId, args.MediaSourceId, StringComparison.OrdinalIgnoreCase))
            && (string.IsNullOrEmpty(PlaySessionId) || string.IsNullOrEmpty(args.PlaySessionId) || PlaySessionId == args.PlaySessionId);
    }

    private sealed class LightClock(long position, bool paused)
    {
        private long Position { get; set; } = position;
        public long ReportedAt { get; private set; } = Stopwatch.GetTimestamp();
        public bool Paused { get; private set; } = paused;
        public long? Duration { get; set; }
        public Scene[]? Timeline { get; set; }
        public Dictionary<string, int> SceneIndices { get; } = new(StringComparer.Ordinal);

        public long PositionAt(long now) => Paused
            ? Position
            : Position + Math.Min(long.MaxValue - Position, Stopwatch.GetElapsedTime(ReportedAt, now).Ticks);

        public bool Report(long position, bool paused, long now)
        {
            var seek = position < Position || Math.Abs(position - PositionAt(now)) > TimeSpan.TicksPerSecond;
            if (seek)
            {
                SceneIndices.Clear();
            }

            Position = position;
            Paused = paused;
            ReportedAt = now;
            return seek;
        }
    }
}
