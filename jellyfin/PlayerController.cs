using System.Text.Json.Serialization;
using MediaBrowser.Common.Api;
using MediaBrowser.Controller.Net;
using Microsoft.AspNetCore.Authorization;
using Microsoft.AspNetCore.Mvc;
using Microsoft.Extensions.DependencyInjection;

namespace HueSync.Jellyfin;

[ApiController]
[Route("HueSync")]
public sealed class PlayerController(IAuthorizationContext authorization) : ControllerBase
{
    [HttpGet("Player.js")]
    public FileStreamResult PlayerScript() => Resource("HueSync.Player.js", "text/javascript");

    [Authorize(Policy = Policies.RequiresElevation)]
    [HttpPut("Settings")]
    public IActionResult SetSettings([FromBody] LightingSettings settings)
    {
        if (settings.HomeAssistantToken is { } token && (settings.ClearHomeAssistantToken || !LightSettings.IsValidToken(token.Trim())))
        {
            return BadRequest();
        }

        Plugin.Instance!.SaveSettings(settings);
        return NoContent();
    }

    [Authorize]
    [ResponseCache(NoStore = true, Location = ResponseCacheLocation.None)]
    [HttpGet("PlaybackLights")]
    public async Task<ActionResult<PlaybackLights>> GetPlaybackLights()
    {
        var caller = await authorization.GetAuthorizationInfo(HttpContext);
        var state = Sync.GetPlaybackLights(caller.UserId, caller.DeviceId);
        return state is null ? Conflict() : state;
    }

    [Authorize]
    [HttpPut("PlaybackLights")]
    public async Task<ActionResult<PlaybackLights>> SetPlaybackLights([FromBody] PlaybackLightSelection selection)
    {
        var caller = await authorization.GetAuthorizationInfo(HttpContext);
        var state = Sync.SetPlaybackLights(caller.UserId, caller.DeviceId, selection);
        return state is null ? Conflict() : state;
    }

    [Authorize(Policy = Policies.RequiresElevation)]
    [HttpGet("CalibrationClip")]
    public FileStreamResult CalibrationClip() => Resource("HueSync.Calibration.mp4", "video/mp4");

    [Authorize(Policy = Policies.RequiresElevation)]
    [HttpPut("Calibration")]
    public async Task<IActionResult> SetCalibration([FromBody] CalibrationProgress progress)
    {
        var caller = await authorization.GetAuthorizationInfo(HttpContext);
        if (progress.PositionTicks is < 0 or > PlaybackSync.CalibrationDurationTicks
            || !Guid.TryParseExact(progress.Id, "N", out var calibrationId))
        {
            return BadRequest();
        }

        return Sync.ReportCalibration(caller.UserId, caller.DeviceId, calibrationId, progress) ? NoContent() : Conflict();
    }

    [Authorize(Policy = Policies.RequiresElevation)]
    [HttpPut("CalibrationLead")]
    public async Task<IActionResult> SaveCalibrationLead([FromBody] CalibrationLead lead)
    {
        if (!Guid.TryParseExact(lead.Id, "N", out var calibrationId)
            || lead.LeadMilliseconds is < -PluginConfiguration.MaxLightLeadMilliseconds or > PluginConfiguration.MaxLightLeadMilliseconds)
        {
            return BadRequest();
        }

        var caller = await authorization.GetAuthorizationInfo(HttpContext);
        var entity = Sync.GetCalibrationEntity(caller.UserId, caller.DeviceId, calibrationId);
        return entity is not null && Plugin.Instance?.SaveLightLead(entity, lead.LeadMilliseconds) == true ? NoContent() : Conflict();
    }

    [Authorize(Policy = Policies.RequiresElevation)]
    [HttpDelete("Calibration")]
    public async Task<IActionResult> EndCalibration([FromQuery] string id)
    {
        if (!Guid.TryParseExact(id, "N", out var calibrationId))
        {
            return BadRequest();
        }

        var caller = await authorization.GetAuthorizationInfo(HttpContext);
        Sync.EndCalibration(caller.UserId, caller.DeviceId, calibrationId);
        return NoContent();
    }

    private PlaybackSync Sync => HttpContext.RequestServices.GetRequiredService<PlaybackSync>();

    private FileStreamResult Resource(string name, string contentType) =>
        File(typeof(PlayerController).Assembly.GetManifestResourceStream(name)!, contentType);
}

public sealed record PlaybackLights(
    [property: JsonPropertyName("playbackId")] Guid PlaybackId,
    [property: JsonPropertyName("enabled")] bool Enabled,
    [property: JsonPropertyName("availableBulbs")] string[] AvailableBulbs,
    [property: JsonPropertyName("selectedBulbs")] string[] SelectedBulbs,
    [property: JsonPropertyName("analyzing")] bool Analyzing,
    [property: JsonPropertyName("analysisQueuePosition")] int? AnalysisQueuePosition,
    [property: JsonPropertyName("analysisPercent")] int? AnalysisPercent);
public sealed record PlaybackLightSelection(Guid PlaybackId, bool Enabled, string[] SelectedBulbs);
public sealed record LightingSettings(bool Enabled, string HomeAssistantUrl, string LightEntities, string DeviceId,
    string? HomeAssistantToken, bool ClearHomeAssistantToken);
public sealed record CalibrationProgress(string Id, string EntityId, long PositionTicks, bool Paused, int LeadMilliseconds);
public sealed record CalibrationLead(string Id, int LeadMilliseconds);
