using System.Text;
using Microsoft.AspNetCore.Builder;
using Microsoft.AspNetCore.Hosting;
using Microsoft.AspNetCore.Http;
using Microsoft.Net.Http.Headers;

namespace HueSync.Jellyfin;

internal sealed class PlayerStartup : IStartupFilter
{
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
                buffer.Position = 0;
                if (response.StatusCode != StatusCodes.Status200OK
                    || response.ContentType?.StartsWith("text/html", StringComparison.OrdinalIgnoreCase) != true)
                {
                    await buffer.CopyToAsync(output, context.RequestAborted);
                    return;
                }

                using var reader = new StreamReader(buffer);
                var html = await reader.ReadToEndAsync(context.RequestAborted);
                var head = html.IndexOf("</head>", StringComparison.OrdinalIgnoreCase);
                if (head >= 0)
                {
                    html = html.Insert(head, "<script defer src=\"../HueSync/Player.js\"></script>");
                }

                var bytes = Encoding.UTF8.GetBytes(html);
                response.ContentLength = bytes.Length;
                response.Headers.Remove(HeaderNames.ETag);
                response.Headers.Remove(HeaderNames.LastModified);
                response.Headers[HeaderNames.CacheControl] = "no-cache";
                await output.WriteAsync(bytes, context.RequestAborted);
            }
            finally
            {
                response.Body = output;
            }
        });
        next(app);
    };
}
