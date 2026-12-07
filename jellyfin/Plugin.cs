using MediaBrowser.Common.Configuration;
using MediaBrowser.Common.Plugins;
using MediaBrowser.Controller;
using MediaBrowser.Controller.Events;
using MediaBrowser.Controller.Events.Session;
using MediaBrowser.Controller.Library;
using MediaBrowser.Controller.Plugins;
using MediaBrowser.Model.Plugins;
using MediaBrowser.Model.Serialization;
using Microsoft.AspNetCore.Hosting;
using Microsoft.Extensions.DependencyInjection;

namespace HueSync.Jellyfin;

public sealed class Plugin : BasePlugin<PluginConfiguration>, IHasWebPages
{
    public Plugin(IApplicationPaths applicationPaths, IXmlSerializer xmlSerializer) : base(applicationPaths, xmlSerializer)
    {
        Instance = this;
    }

    public override string Name => "Hue Sync";
    public override string Description => "Sync Home Assistant lights with video scene colors.";
    public override Guid Id => Guid.Parse("40328a87-83cf-41e6-bb91-d06352734703");

    internal static Plugin? Instance { get; private set; }

    public IEnumerable<PluginPageInfo> GetPages() =>
        [new() { Name = "HueSync", EmbeddedResourcePath = "HueSync.Jellyfin.Configuration.html" }];
}

public sealed class PluginConfiguration : BasePluginConfiguration
{
    internal const int MaxLightLeadMilliseconds = 5000;

    public bool Enabled { get; set; }
    public int LightLeadMilliseconds { get; set; }
    public string HomeAssistantUrl { get; set; } = "";
    public string LightEntities { get; set; } = "";
    public string DeviceId { get; set; } = "";
}

public sealed class PluginServices : IPluginServiceRegistrator
{
    public void RegisterServices(IServiceCollection services, IServerApplicationHost applicationHost)
    {
        services.AddSingleton<TimelineStore>();
        services.AddSingleton<HomeAssistant>();
        services.AddTransient<IStartupFilter, PlayerStartup>();
        services.AddSingleton<PlaybackSync>();
        services.AddHostedService(provider => provider.GetRequiredService<PlaybackSync>());
        services.AddSingleton<IEventConsumer<PlaybackStartEventArgs>>(provider => provider.GetRequiredService<PlaybackSync>());
        services.AddSingleton<IEventConsumer<PlaybackProgressEventArgs>>(provider => provider.GetRequiredService<PlaybackSync>());
        services.AddSingleton<IEventConsumer<PlaybackStopEventArgs>>(provider => provider.GetRequiredService<PlaybackSync>());
        services.AddSingleton<IEventConsumer<SessionEndedEventArgs>>(provider => provider.GetRequiredService<PlaybackSync>());
    }
}
