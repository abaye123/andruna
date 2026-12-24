using System.Net;
using System.Net.Sockets;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.RegularExpressions;
using Andruna.Manager.Core.Diagnostics;

namespace Andruna.Manager.Tests;

/// <summary>
/// services/report-worker as the tests play it, on a loopback socket, so the
/// production HTTP client runs as it is and a connection can really be cut
/// in the middle. The upload keeps the parts it got, as the worker does.
/// </summary>
internal sealed class FakeReportWorker : IDisposable
{
    public const string Ticket = "00112233445566778899aabbccddeeff";

    private readonly TcpListener _listener = new(IPAddress.Loopback, 0);
    private readonly CancellationTokenSource _stop = new();
    private readonly Lock _lock = new();

    public FakeReportWorker()
    {
        _listener.Start();
        Endpoint = new ReportEndpointConfig(new Uri($"http://127.0.0.1:{((IPEndPoint)_listener.LocalEndpoint).Port}/"), "test-key");
        _ = Task.Run(AcceptAsync);
    }

    public sealed record Request(string Method, string Path, byte[] Body, string Head)
    {
        public string Line => $"{Method} {Path}";

        public JsonElement Json => JsonDocument.Parse(Body).RootElement;
    }

    public ReportEndpointConfig Endpoint { get; }

    /// <summary>Every request that came whole.</summary>
    public List<Request> Requests { get; } = [];

    /// <summary>Answers before the worker's own; null: that one.</summary>
    public Func<Request, (int Status, string Json)?>? Answer { get; set; }

    /// <summary>After how many bytes of the body the connection is cut; null: not.</summary>
    public Func<string, int?>? Cut { get; set; }

    /// <summary>Slows the parts down (screenshots of an upload on its way).</summary>
    public TimeSpan PartDelay { get; set; }

    public string RetryAfter { get; set; } = string.Empty;

    public bool TakesFiles { get; set; } = true;

    public int PartBytes { get; set; } = 65_536;

    /// <summary>Forgets the last upload.</summary>
    public void Reset()
    {
        lock (_lock)
        {
            Requests.Clear();
            Files.Clear();
            (Finished, Cancelled) = (false, false);
        }
    }

    /// <summary>The announced files and what of them is here.</summary>
    public List<(string Name, long Size, string Sha256, string Md5, SortedDictionary<int, byte[]> Parts)> Files { get; } = [];

    public bool Finished { get; private set; }

    public bool Cancelled { get; private set; }

    public string[] Lines()
    {
        lock (_lock)
        {
            return Requests.Select(r => r.Line).ToArray();
        }
    }

    /// <summary>Whether the parts of a file are what was announced.</summary>
    public bool IsWhole(int i)
    {
        var f = Files[i];
        var bytes = f.Parts.Values.SelectMany(p => p).ToArray();
        return bytes.Length == f.Size && Convert.ToHexStringLower(SHA256.HashData(bytes)) == f.Sha256
            && Convert.ToHexStringLower(MD5.HashData(f.Parts.Values.SelectMany(MD5.HashData).ToArray())) == f.Md5;
    }

    private async Task AcceptAsync()
    {
        while (!_stop.IsCancellationRequested)
        {
            TcpClient client;
            try
            {
                client = await _listener.AcceptTcpClientAsync(_stop.Token);
            }
            catch (Exception e) when (e is OperationCanceledException or SocketException or ObjectDisposedException)
            {
                return;
            }

            _ = Task.Run(() => ServeAsync(client));
        }
    }

    private async Task ServeAsync(TcpClient client)
    {
        using var _ = client;
        try
        {
            var stream = client.GetStream();
            var head = new List<byte>();
            var one = new byte[1];
            while (!(head.Count > 3 && head[^1] == '\n' && head[^3] == '\n'))
            {
                if (await stream.ReadAsync(one) == 0)
                {
                    return;
                }

                head.Add(one[0]);
            }

            var text = Encoding.ASCII.GetString(head.ToArray());
            var first = text.Split(' ');
            var length = Regex.Match(text, @"(?im)^content-length:\s*(\d+)") is { Success: true } m ? int.Parse(m.Groups[1].Value) : 0;
            var cut = Cut?.Invoke($"{first[0]} {first[1]}");
            var body = new byte[Math.Min(length, cut ?? length)];
            await stream.ReadExactlyAsync(body);
            if (cut is not null)
            {
                client.Client.LingerState = new LingerOption(true, 0);
                return;
            }

            var request = new Request(first[0], first[1], body, text);
            (int Status, string Json) answer;
            if (request.Method == "PUT" && PartDelay > TimeSpan.Zero)
            {
                await Task.Delay(PartDelay, _stop.Token);
            }

            lock (_lock)
            {
                Requests.Add(request);
                answer = Answer?.Invoke(request) ?? Own(request);
            }

            var bytes = Encoding.UTF8.GetBytes(answer.Json);
            var etag = $"\"{Convert.ToHexStringLower(MD5.HashData(bytes))}\"";
            var same = answer.Status == 200 && request.Method == "GET" && text.Contains(etag, StringComparison.Ordinal);
            var status = same ? "304 Not Modified" : answer.Status + " Status";
            var reply = $"HTTP/1.1 {status}\r\nContent-Type: application/json\r\nETag: {etag}\r\n{RetryAfter}Content-Length: {(same ? 0 : bytes.Length)}\r\nConnection: close\r\n\r\n";
            await stream.WriteAsync(Encoding.ASCII.GetBytes(reply));
            if (!same)
            {
                await stream.WriteAsync(bytes);
            }

            await stream.FlushAsync();
        }
        catch (Exception e) when (e is IOException or SocketException or OperationCanceledException or ObjectDisposedException)
        {
            // The program hung up.
        }
    }

    private (int Status, string Json) Own(Request r)
    {
        var path = r.Path.Split('?')[0];
        switch (r.Method, path)
        {
            case ("GET", "/service"):
                var files = TakesFiles ? $$"""{"max_bytes":524288000,"max_files":60,"part_bytes":{{PartBytes}},"days":30}""" : "null";
                return (200, $$"""{"ok":true,"files":{{files}},"issues":true,"replies":true}""");
            case ("POST", "/report"):
                foreach (var f in r.Json.TryGetProperty("installation_files", out var list) ? list.EnumerateArray() : default)
                {
                    Files.Add((f.GetProperty("name").GetString()!, f.GetProperty("size").GetInt64(), f.GetProperty("sha256").GetString()!, f.GetProperty("md5").GetString()!, []));
                }

                var upload = Files.Count == 0 ? string.Empty
                    : TakesFiles ? $$""","files":{"upload":"{{Ticket}}","error":null,"seconds":86400}""" : ""","files":{"upload":null,"error":"storage_full"}""";
                return (201, """{"ok":true,"issue":42,"url":"https://github.com/abaye123/andruna/issues/42","duplicate":false,"follow":{"comment":null,"comments":0}""" + upload + "}");
            case ("GET", "/files"):
                return (200, $$"""{"ok":true,"finished":{{(Finished ? "true" : "false")}},"files":[{{string.Join(",", Files.Select((f, i) => $$"""{"stored":{{(Finished && IsWhole(i) ? "true" : "false")}},"parts":[{{string.Join(",", f.Parts.Keys)}}]}"""))}}]}""");
            case ("PUT", _) when Regex.Match(path, @"^/files/(\d+)/(\d+)$") is { Success: true } m:
                Files[int.Parse(m.Groups[1].Value)].Parts[int.Parse(m.Groups[2].Value)] = r.Body;
                return (200, """{"ok":true}""");
            case ("POST", "/files/finish"):
                var whole = Files.Select((_, i) => IsWhole(i)).ToList();
                var said = string.Join(",", whole.Select(w => w ? "true" : "false"));
                if (whole.Contains(false) && !r.Path.Contains("partial=1", StringComparison.Ordinal))
                {
                    return (409, $$"""{"ok":false,"error":"incomplete","files":[{{said}}]}""");
                }

                Finished = true;
                return (200, $$"""{"ok":true,"issue":42,"files":[{{said}}]}""");
            case ("DELETE", "/files"):
                Cancelled = !Finished;
                return (200, $$"""{"ok":true,"cancelled":{{(Cancelled ? "true" : "false")}}}""");
            default:
                return (404, """{"ok":false,"error":"not_found"}""");
        }
    }

    public void Dispose()
    {
        _stop.Cancel();
        _listener.Stop();
    }
}
