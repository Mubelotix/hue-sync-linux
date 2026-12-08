using System.Net.Http.Headers;
using System.Net.Http.Json;
using System.Text.RegularExpressions;

namespace HueSync.Jellyfin;

internal sealed record LightSettings(Uri BaseUrl, string Token, string[] Entities)
{
    public static LightSettings Read(PluginConfiguration config)
    {
        if (!Uri.TryCreate(config.HomeAssistantUrl.Trim().TrimEnd('/') + "/", UriKind.Absolute, out var url)
            || url.Scheme is not ("http" or "https") || string.IsNullOrEmpty(url.Host)
            || url.UserInfo.Length != 0 || url.Query.Length != 0 || url.Fragment.Length != 0)
        {
            throw new InvalidDataException("Provide an HTTP(S) Home Assistant base URL without credentials, query, or fragment");
        }

        var entities = config.LightEntities.Split(',', StringSplitOptions.TrimEntries | StringSplitOptions.RemoveEmptyEntries);
        if (entities.Length == 0 || entities.Distinct().Count() != entities.Length
            || entities.Any(id => !Regex.IsMatch(id, @"\Alight\.[a-z0-9_]+\z")))
        {
            throw new InvalidDataException("Provide a comma-separated list of distinct Home Assistant light entity IDs");
        }

        var token = config.HomeAssistantToken?.Trim();
        if (string.IsNullOrEmpty(token))
        {
            token = Environment.GetEnvironmentVariable("HA_TOKEN")?.Trim();
            var tokenFile = Environment.GetEnvironmentVariable("HA_TOKEN_FILE");
            if (string.IsNullOrEmpty(token) && !string.IsNullOrEmpty(tokenFile))
            {
                token = File.ReadAllText(tokenFile).Trim();
            }
        }

        if (token is null || !IsValidToken(token))
        {
            throw new InvalidDataException("Set a valid Home Assistant access token in the plugin settings or through HA_TOKEN or HA_TOKEN_FILE");
        }

        return new LightSettings(url, token, entities);
    }

    internal static bool IsValidToken(string token) => token.Length > 0 && token.All(c => c > ' ' && c < '\x7f');
}

internal readonly record struct Rgb(int Red, int Green, int Blue);

internal sealed class HomeAssistant : IDisposable
{
    private readonly HttpClient _client = new(new HttpClientHandler { AllowAutoRedirect = false })
    {
        Timeout = TimeSpan.FromSeconds(3),
    };

    public async Task SetLightAsync(LightSettings settings, string entity, Rgb color, CancellationToken cancellationToken)
    {
        var brightness = Math.Max(color.Red, Math.Max(color.Green, color.Blue));
        var service = brightness == 0 ? "turn_off" : "turn_on";
        using var request = new HttpRequestMessage(HttpMethod.Post, new Uri(settings.BaseUrl, "api/services/light/" + service));
        request.Headers.Authorization = new AuthenticationHeaderValue("Bearer", settings.Token);
        request.Content = brightness == 0
            ? JsonContent.Create(new { entity_id = entity, transition = 0 })
            : JsonContent.Create(new { entity_id = entity, brightness, xy_color = ToXy(color), transition = 0 });
        cancellationToken.ThrowIfCancellationRequested();
        using var response = await _client.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, cancellationToken);
        response.EnsureSuccessStatusCode();
    }

    private static double[] ToXy(Rgb color)
    {
        static double Linear(int channel)
        {
            var value = channel / 255.0;
            return value > 0.04045 ? Math.Pow((value + 0.055) / 1.055, 2.4) : value / 12.92;
        }

        // Convert sRGB to CIE xy chromaticity for Home Assistant.
        var r = Linear(color.Red);
        var g = Linear(color.Green);
        var b = Linear(color.Blue);
        var x = (0.4124564 * r) + (0.3575761 * g) + (0.1804375 * b);
        var y = (0.2126729 * r) + (0.7151522 * g) + (0.0721750 * b);
        var z = (0.0193339 * r) + (0.119192 * g) + (0.9503041 * b);
        return [x / (x + y + z), y / (x + y + z)];
    }

    public void Dispose() => _client.Dispose();
}
