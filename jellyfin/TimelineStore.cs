using System.Diagnostics;
using System.Globalization;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using MediaBrowser.Common.Configuration;
using MediaBrowser.Controller.MediaEncoding;
using Microsoft.Extensions.Logging;

namespace HueSync.Jellyfin;

internal sealed record Scene(long PositionTicks, int[][] Colors);

internal sealed class TimelineStore(IApplicationPaths paths, IMediaEncoder encoder, ILogger<TimelineStore> logger)
{
    private static readonly JsonSerializerOptions JsonOptions = new(JsonSerializerDefaults.Web);

    public Task<Scene[]?> TryLoadAsync(string path, int streamIndex, CancellationToken cancellationToken) =>
        TryReadCacheAsync(CachePath(new FileInfo(path), streamIndex), cancellationToken);

    private string CachePath(FileInfo source, int streamIndex)
    {
        // Change the cache version when the analysis or timeline format changes.
        var key = JsonSerializer.SerializeToUtf8Bytes(new { Version = 3, source.FullName, source.Length, source.LastWriteTimeUtc, streamIndex });
        return Path.Combine(paths.CachePath, "hue-sync", Convert.ToHexString(SHA256.HashData(key)) + ".json");
    }

    private async Task<Scene[]?> TryReadCacheAsync(string cachePath, CancellationToken cancellationToken)
    {
        if (File.Exists(cachePath))
        {
            try
            {
                await using var saved = File.OpenRead(cachePath);
                return await ReadTimelineAsync(saved, cancellationToken);
            }
            catch (Exception ex) when (ex is IOException or JsonException or InvalidDataException)
            {
                logger.LogWarning(ex, "Could not read the cached HomeAssistant Lights timeline; reanalyzing");
            }
        }
        return null;
    }

    public async Task<Scene[]> LoadOrAnalyzeAsync(string path, int streamIndex, long? duration, Action<int> progress,
        CancellationToken cancellationToken)
    {
        var source = new FileInfo(path);
        var cachePath = CachePath(source, streamIndex);
        // A different library item can refer to the same file and fill the cache while this job waits.
        if (await TryReadCacheAsync(cachePath, cancellationToken) is { } cached)
        {
            return cached;
        }
        logger.LogInformation("Analyzing HomeAssistant Lights scenes in {File}", source.Name);
        var timeline = await AnalyzeAsync(source.FullName, streamIndex, duration, progress, cancellationToken);
        var current = new FileInfo(path);
        if (current.Length != source.Length || current.LastWriteTimeUtc != source.LastWriteTimeUtc)
        {
            throw new IOException("The media file changed during scene analysis");
        }

        var temporary = cachePath + "." + Guid.NewGuid().ToString("N") + ".tmp";
        try
        {
            Directory.CreateDirectory(Path.GetDirectoryName(cachePath)!);
            await using (var output = File.Create(temporary))
            {
                await JsonSerializer.SerializeAsync(output, timeline, JsonOptions, cancellationToken);
            }

            File.Move(temporary, cachePath, overwrite: true);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            logger.LogWarning(ex, "Could not cache the HomeAssistant Lights timeline");
        }
        finally
        {
            if (File.Exists(temporary))
            {
                try
                {
                    File.Delete(temporary);
                }
                catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
                {
                    logger.LogWarning(ex, "Could not remove temporary HomeAssistant Lights cache file");
                }
            }
        }

        logger.LogInformation("HomeAssistant Lights analysis completed for {File}: {Count} scenes", source.Name, timeline.Length);
        return timeline;
    }

    private async Task<Scene[]> AnalyzeAsync(string path, int streamIndex, long? duration, Action<int> progress,
        CancellationToken cancellationToken)
    {
        cancellationToken.ThrowIfCancellationRequested();
        var architecture = RuntimeInformation.ProcessArchitecture switch
        {
            Architecture.X64 => "x64",
            Architecture.Arm64 => "arm64",
            _ => throw new PlatformNotSupportedException("HomeAssistant Lights supports Linux x64 and arm64"),
        };
        if (!OperatingSystem.IsLinux())
        {
            throw new PlatformNotSupportedException("HomeAssistant Lights supports Linux x64 and arm64");
        }

        var executable = Path.Combine(Path.GetDirectoryName(typeof(Plugin).Assembly.Location)!, $"hue-scene-analyzer-linux-{architecture}");
        var mode = File.GetUnixFileMode(executable);
        if (!mode.HasFlag(UnixFileMode.UserExecute))
        {
            File.SetUnixFileMode(executable, mode | UnixFileMode.UserExecute);
        }

        var startInfo = new ProcessStartInfo(executable)
        {
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            UseShellExecute = false,
            ArgumentList =
            {
                encoder.EncoderPath, path, streamIndex.ToString(CultureInfo.InvariantCulture),
                Math.Max(0, duration ?? 0).ToString(CultureInfo.InvariantCulture),
            },
        };
        startInfo.Environment.Remove("HA_TOKEN");
        startInfo.Environment.Remove("HA_TOKEN_FILE");
        using var process = Process.Start(startInfo) ?? throw new IOException("Could not start the scene analyzer");
        if (duration is > 0)
        {
            progress(0);
        }
        var errors = ReadDiagnosticsAsync(process.StandardError, progress);
        try
        {
            // Read the two pipes concurrently, then check the exit code before accepting output.
            using var output = new MemoryStream();
            await process.StandardOutput.BaseStream.CopyToAsync(output, cancellationToken);
            await process.WaitForExitAsync(cancellationToken);
            var diagnostics = (await errors).Trim();
            if (process.ExitCode != 0)
            {
                throw new IOException($"Scene analyzer exited with code {process.ExitCode}: {diagnostics}");
            }

            output.Position = 0;
            return await ReadTimelineAsync(output, cancellationToken);
        }
        finally
        {
            try
            {
                if (!process.HasExited)
                {
                    process.Kill(entireProcessTree: true);
                }
            }
            catch (InvalidOperationException) when (process.HasExited)
            {
                // The analyzer finished while cancellation was being handled.
            }

            await process.WaitForExitAsync();
            await errors;
        }
    }

    private static async Task<string> ReadDiagnosticsAsync(StreamReader stream, Action<int> progress)
    {
        const string prefix = "analysis-progress:";
        var diagnostics = new StringBuilder();
        while (await stream.ReadLineAsync() is { } line)
        {
            if (line.StartsWith(prefix, StringComparison.Ordinal)
                && int.TryParse(line.AsSpan(prefix.Length), NumberStyles.None, CultureInfo.InvariantCulture, out var percent)
                && percent is >= 0 and < 100)
            {
                progress(percent);
            }
            else if (diagnostics.Length < 8192)
            {
                diagnostics.AppendLine(line[..Math.Min(line.Length, 8192 - diagnostics.Length)]);
            }
        }

        return diagnostics.ToString();
    }

    private static async Task<Scene[]> ReadTimelineAsync(Stream stream, CancellationToken cancellationToken)
    {
        var timeline = await JsonSerializer.DeserializeAsync<Scene[]>(stream, JsonOptions, cancellationToken);
        if (timeline is not { Length: > 0 } || timeline[0]?.PositionTicks != 0)
        {
            throw new InvalidDataException("The HomeAssistant Lights timeline has no initial scene");
        }

        long previous = -1;
        foreach (var scene in timeline)
        {
            if (scene is null || scene.PositionTicks <= previous || scene.Colors is not { Length: > 0 }
                || scene.Colors.Any(color => color is not { Length: 3 } || color.Any(channel => channel is < 0 or > 255)))
            {
                throw new InvalidDataException("The HomeAssistant Lights timeline contains an invalid scene");
            }

            previous = scene.PositionTicks;
        }

        return timeline;
    }
}
