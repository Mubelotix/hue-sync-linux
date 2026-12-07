using MediaBrowser.Common.Api;
using MediaBrowser.Controller.Net;
using Microsoft.AspNetCore.Authorization;
using Microsoft.AspNetCore.Mvc;
using Microsoft.Extensions.DependencyInjection;

namespace HueSync.Jellyfin;

[ApiController]
[Route("HueSync")]
public sealed class CalibrationController(IAuthorizationContext authorization) : ControllerBase
{
    [HttpGet("Player.js")]
    public FileStreamResult PlayerScript() => Resource("HueSync.Player.js", "text/javascript");

    [Authorize(Policy = Policies.RequiresElevation)]
    [HttpGet("CalibrationClip")]
    public FileStreamResult CalibrationClip() => Resource("HueSync.Calibration.mp4", "video/mp4");

    [Authorize(Policy = Policies.RequiresElevation)]
    [HttpPut("Calibration")]
    public async Task<IActionResult> SetCalibration([FromBody] CalibrationProgress progress)
    {
        var caller = await authorization.GetAuthorizationInfo(HttpContext);
        var sync = HttpContext.RequestServices.GetRequiredService<PlaybackSync>();
        if (progress.PositionTicks is < 0 or > PlaybackSync.CalibrationDurationTicks
            || !Guid.TryParseExact(progress.Id, "N", out var calibrationId))
        {
            return BadRequest();
        }

        return sync.ReportCalibration(caller.UserId, caller.DeviceId, calibrationId, progress) ? NoContent() : Conflict();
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
        HttpContext.RequestServices.GetRequiredService<PlaybackSync>().EndCalibration(caller.UserId, caller.DeviceId, calibrationId);
        return NoContent();
    }

    private FileStreamResult Resource(string name, string contentType) =>
        File(typeof(CalibrationController).Assembly.GetManifestResourceStream(name)!, contentType);
}

public sealed record CalibrationProgress(string Id, long PositionTicks, bool Paused, int LeadMilliseconds);
