using MediaBrowser.Common.Api;
using Microsoft.AspNetCore.Authorization;
using Microsoft.AspNetCore.Mvc;

namespace HueSync.Jellyfin;

[ApiController]
[Authorize(Policy = Policies.RequiresElevation)]
[Route("HueSync/CalibrationClip")]
public sealed class CalibrationController : ControllerBase
{
    [HttpGet]
    public FileStreamResult Download() => File(
        typeof(CalibrationController).Assembly.GetManifestResourceStream("HueSync.Calibration.mp4")!,
        "video/mp4",
        "Hue Sync Calibration.mp4");
}
