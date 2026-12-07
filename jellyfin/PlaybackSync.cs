using System.Diagnostics;
using System.Threading.Channels;
using MediaBrowser.Controller.Entities;
using MediaBrowser.Controller.Events;
using MediaBrowser.Controller.Events.Session;
using MediaBrowser.Controller.Library;
using MediaBrowser.Model.Entities;
using MediaBrowser.Model.MediaInfo;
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
    private readonly Lock _gate = new();
    private readonly Channel<Playback> _analysis = Channel.CreateUnbounded<Playback>(new() { SingleReader = true });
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
                var estimated = current.PositionAt(now);
                var position = args.PlaybackPositionTicks is >= 0 ? args.PlaybackPositionTicks.Value : estimated;
                if (args.IsPaused || Math.Abs(position - estimated) > TimeSpan.TicksPerSecond)
                {
                    _lightUpdate?.Cancel();
                }

                current.Position = position;
                current.ReportedAt = now;
                current.Paused = args.IsPaused;
            }
        }

        return Task.CompletedTask;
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
    }

    protected override Task ExecuteAsync(CancellationToken stoppingToken) =>
        Task.WhenAll(AnalyzeAsync(stoppingToken), UpdateLightsAsync(stoppingToken));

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
                    playback.Duration = source.RunTimeTicks;
                    playback.Timeline = timeline;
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
        using var timer = new PeriodicTimer(TimeSpan.FromMilliseconds(100));
        while (await timer.WaitForNextTickAsync(stoppingToken))
        {
            Playback playback;
            Scene scene;
            CancellationTokenSource update;
            lock (_gate)
            {
                if (Plugin.Instance?.Configuration.Enabled != true)
                {
                    ClearPlayback();
                }

                if (_active is not { Paused: false, Timeline: { } timeline } current)
                {
                    continue;
                }

                var now = Stopwatch.GetTimestamp();
                var position = current.PositionAt(now);
                if (Stopwatch.GetElapsedTime(current.ReportedAt, now) > TimeSpan.FromMinutes(1)
                    || (current.Duration is > 0 && position >= current.Duration))
                {
                    continue;
                }

                scene = SceneAt(timeline, position);
                playback = current;
                update = CancellationTokenSource.CreateLinkedTokenSource(stoppingToken);
                _lightUpdate = update;
            }

            try
            {
                await ApplySceneAsync(playback, scene, update.Token);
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

    private async Task ApplySceneAsync(Playback playback, Scene scene, CancellationToken cancellationToken)
    {
        var now = Stopwatch.GetTimestamp();
        var updates = new List<Task<(string Entity, Rgb Color, bool Success)>>();
        for (var index = 0; index < playback.Settings.Entities.Length; index++)
        {
            var entity = playback.Settings.Entities[index];
            var rgb = scene.Colors[index % scene.Colors.Length];
            var color = new Rgb(rgb[0], rgb[1], rgb[2]);
            if (playback.Delivered.TryGetValue(entity, out var previous) && previous.Color == color
                && (previous.Success || Stopwatch.GetElapsedTime(previous.AttemptedAt, now) < TimeSpan.FromSeconds(1)))
            {
                continue;
            }

            updates.Add(SendAsync(entity, color));
        }

        foreach (var result in await Task.WhenAll(updates))
        {
            // After a canceled request, its final state is unknown: allow the next active scene to overwrite it.
            playback.Delivered[result.Entity] = (result.Color, result.Success, cancellationToken.IsCancellationRequested ? 0 : now);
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

    private static Scene SceneAt(Scene[] timeline, long ticks)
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

        return timeline[first];
    }

    private sealed class Playback(Video video, PlaybackStartEventArgs args, LightSettings settings)
    {
        public Video Video { get; } = video;
        public string SessionId { get; } = args.Session.Id;
        public string? PlaySessionId { get; } = args.PlaySessionId;
        public string MediaSourceId { get; } = string.IsNullOrEmpty(args.MediaSourceId) ? video.Id.ToString("N") : args.MediaSourceId;
        public LightSettings Settings { get; } = settings;
        public long Position { get; set; } = Math.Max(0, args.PlaybackPositionTicks ?? 0);
        public long ReportedAt { get; set; } = Stopwatch.GetTimestamp();
        public bool Paused { get; set; } = args.Session.PlayState?.IsPaused == true;
        public long? Duration { get; set; }
        public Scene[]? Timeline { get; set; }
        public Dictionary<string, (Rgb Color, bool Success, long AttemptedAt)> Delivered { get; } = new();

        public long PositionAt(long now) => Paused
            ? Position
            : Position + Math.Min(long.MaxValue - Position, Stopwatch.GetElapsedTime(ReportedAt, now).Ticks);

        public bool Matches(PlaybackProgressEventArgs args) => SessionId == args.Session?.Id
            && (args.Item is null || Video.Id == args.Item.Id)
            && (string.IsNullOrEmpty(args.MediaSourceId) || string.Equals(MediaSourceId, args.MediaSourceId, StringComparison.OrdinalIgnoreCase))
            && (string.IsNullOrEmpty(PlaySessionId) || string.IsNullOrEmpty(args.PlaySessionId) || PlaySessionId == args.PlaySessionId);
    }
}
