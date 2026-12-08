using System.Text;
using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.Hosting;
using Microsoft.AspNetCore.Http;
using Microsoft.Net.Http.Headers;

namespace HueSync.Jellyfin;

internal sealed class PlayerStartup : IStartupFilter
{
    private static readonly UTF8Encoding Utf8 = new(encoderShouldEmitUTF8Identifier: false, throwOnInvalidBytes: true);
    private static readonly string PlayerScriptTag =
        $"<script defer src=\"../HueSync/Player.js?v={typeof(Plugin).Assembly.GetName().Version}\"></script>";

    public Action<IApplicationBuilder> Configure(Action<IApplicationBuilder> next) => app =>
    {
        app.Use(async (context, proceed) =>
        {
            var request = context.Request;
            if (!HttpMethods.IsGet(request.Method)
                || !request.Path.Value!.EndsWith("/web/index.html", StringComparison.OrdinalIgnoreCase)
                    && !request.Path.Value.EndsWith("/web/", StringComparison.OrdinalIgnoreCase))
            {
                await proceed(context);
                return;
            }

            // Let Jellyfin serve its own index, then add the player script without editing web files.
            request.Headers.Remove(HeaderNames.AcceptEncoding);
            request.Headers.Remove(HeaderNames.IfModifiedSince);
            request.Headers.Remove(HeaderNames.IfNoneMatch);
            var response = context.Response;
            var output = response.Body;
            using var buffer = new MemoryStream();
            response.Body = buffer;
            try
            {
                await proceed(context);
                if (!response.HasStarted && !response.Headers.IsReadOnly
                    && response.StatusCode == StatusCodes.Status200OK
                    && response.ContentType?.StartsWith("text/html", StringComparison.OrdinalIgnoreCase) == true
                    && !response.Headers.ContainsKey(HeaderNames.ContentEncoding)
                    && Inject(buffer) is { } bytes)
                {
                    response.ContentLength = bytes.Length;
                    response.Headers.Remove(HeaderNames.ETag);
                    response.Headers.Remove(HeaderNames.LastModified);
                    response.Headers[HeaderNames.CacheControl] = "no-cache";
                    await output.WriteAsync(bytes, context.RequestAborted);
                }
                else
                {
                    buffer.Position = 0;
                    await buffer.CopyToAsync(output, context.RequestAborted);
                }
            }
            finally
            {
                response.Body = output;
            }
        });
        next(app);
    };

    private static byte[]? Inject(MemoryStream buffer)
    {
        try
        {
            var html = Utf8.GetString(buffer.GetBuffer(), 0, (int)buffer.Length);
            var head = html.IndexOf("</head>", StringComparison.OrdinalIgnoreCase);
            return head < 0 ? null : Utf8.GetBytes(html.Insert(head, PlayerScriptTag));
        }
        catch (DecoderFallbackException)
        {
            return null;
        }
    }
}
