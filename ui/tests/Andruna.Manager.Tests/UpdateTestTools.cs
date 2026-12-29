using System.Collections.Concurrent;
using System.Diagnostics;
using System.Globalization;
using System.Net;
using System.Net.Sockets;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using System.Text.Json;
using Andruna.Manager.Core.Updates;

namespace Andruna.Manager.Tests;

/// <summary>
/// A small HTTP server on the loopback address that plays GitHub: the
/// release list and the installer files, with ETags and ranges. It records
/// every request.
/// </summary>
internal sealed class UpdateServer : IDisposable
{
    private readonly TcpListener _listener = new(IPAddress.Loopback, 0);
    private readonly CancellationTokenSource _stop = new();
    private readonly Dictionary<string, (byte[] Bytes, string ETag)> _files = [];
    private readonly Dictionary<string, object> _releases = [];
    private long _sent;

    public UpdateServer()
    {
        _listener.Start();
        _ = AcceptAsync();
    }

    public sealed record Request(string Path, IReadOnlyDictionary<string, string> Headers);

    public ConcurrentQueue<Request> Requests { get; } = new();

    public string Address => $"http://127.0.0.1:{((IPEndPoint)_listener.LocalEndpoint).Port}/";

    public UpdateSource Source(params PinnedSigner[] signers) => new(new Uri(Address + "releases"), Address + "download/", signers);

    public bool Ranges { get; set; } = true;

    /// <summary>Answers every request with this instead.</summary>
    public (int Status, string ContentType, string Body, string Headers)? Instead { get; set; }

    /// <summary>A file's answer stops, with the connection open, after this many bytes, until <see cref="Release"/>.</summary>
    public long? HoldAfter { get; set; }

    public TaskCompletionSource Release { get; set; } = new();

    /// <summary>Cuts the connection after this many bytes of a file, once.</summary>
    public long? CutAfter { get; set; }

    /// <summary>Bytes of installers sent so far.</summary>
    public long Sent => Interlocked.Read(ref _sent);

    public IEnumerable<Request> Downloads => Requests.Where(r => r.Path.StartsWith("/download/", StringComparison.Ordinal));

    public IEnumerable<Request> Checks => Requests.Where(r => r.Path == "/releases");

    private string ListETag => "\"" + Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(List())))[..16] + "\"";

    public UpdateAsset Publish(string version, byte[] installer, string notes = "## What's new\n\n- Better.", bool prerelease = true, bool draft = false, string? digest = null, long? size = null)
    {
        var name = $"Andruna-{version}-setup-arm64-x64.exe";
        var sha = digest ?? Convert.ToHexStringLower(SHA256.HashData(installer));
        var id = _releases.Count + _files.Count + 1L;
        var url = $"{Address}download/v{version}/{name}";
        lock (_files)
        {
            _files[$"/download/v{version}/{name}"] = (installer, $"\"{Convert.ToHexString(MD5.HashData(installer))}\"");
            _releases[version] = new
            {
                tag_name = "v" + version,
                draft,
                prerelease,
                body = notes,
                assets = new object[]
                {
                    new { id = id + 1000, name = $"Andruna-{version}-symbols-x64.zip", size = 5, digest = "sha256:" + new string('0', 64), browser_download_url = url + ".zip" },
                    new { id, name, size = size ?? installer.LongLength, digest = "sha256:" + sha, browser_download_url = url },
                },
            };
        }

        return new UpdateAsset(id, name, url, size ?? installer.LongLength, sha);
    }

    /// <summary>Serves a file at any other path.</summary>
    public void Put(string path, byte[] bytes)
    {
        lock (_files)
        {
            _files[path] = (bytes, $"\"{Convert.ToHexString(MD5.HashData(bytes))}\"");
        }
    }

    public void Withdraw(string version)
    {
        lock (_files)
        {
            _releases.Remove(version);
            _files.Remove($"/download/v{version}/Andruna-{version}-setup-arm64-x64.exe");
        }
    }

    private string List()
    {
        lock (_files)
        {
            return JsonSerializer.Serialize(_releases.Values.Reverse());
        }
    }

    private async Task AcceptAsync()
    {
        try
        {
            while (true)
            {
                var client = await _listener.AcceptTcpClientAsync(_stop.Token);
                _ = Task.Run(async () =>
                {
                    using (client)
                    {
                        try
                        {
                            await AnswerAsync(client.GetStream());
                        }
                        catch (Exception e) when (e is IOException or OperationCanceledException or ObjectDisposedException)
                        {
                            // The client went away.
                        }
                    }
                });
            }
        }
        catch (Exception e) when (e is OperationCanceledException or SocketException or ObjectDisposedException)
        {
        }
    }

    private async Task AnswerAsync(NetworkStream stream)
    {
        var head = new StringBuilder();
        var one = new byte[1];
        while (!head.ToString().EndsWith("\r\n\r\n", StringComparison.Ordinal))
        {
            if (await stream.ReadAsync(one, _stop.Token) == 0)
            {
                return;
            }

            head.Append((char)one[0]);
        }

        var lines = head.ToString().Split("\r\n", StringSplitOptions.RemoveEmptyEntries);
        var headers = lines.Skip(1).Select(l => l.Split(':', 2)).ToDictionary(p => p[0].Trim(), p => p[1].Trim(), StringComparer.OrdinalIgnoreCase);
        var path = lines[0].Split(' ')[1];
        Requests.Enqueue(new Request(path, headers));

        if (Instead is { } other)
        {
            await HeadAsync(stream, other.Status, other.ContentType, Encoding.UTF8.GetByteCount(other.Body), other.Headers);
            await stream.WriteAsync(Encoding.UTF8.GetBytes(other.Body), _stop.Token);
            return;
        }

        if (path == "/releases")
        {
            var etag = ListETag;
            if (headers.GetValueOrDefault("If-None-Match") == etag)
            {
                await HeadAsync(stream, 304, null, 0, $"ETag: {etag}\r\n");
                return;
            }

            var body = Encoding.UTF8.GetBytes(List());
            await HeadAsync(stream, 200, "application/json; charset=utf-8", body.Length, $"ETag: {etag}\r\n");
            await stream.WriteAsync(body, _stop.Token);
            return;
        }

        (byte[] Bytes, string ETag) file;
        lock (_files)
        {
            if (!_files.TryGetValue(path, out file))
            {
                file = ([], string.Empty);
            }
        }

        if (file.Bytes.Length == 0)
        {
            await HeadAsync(stream, 404, "text/plain", 0, string.Empty);
            return;
        }

        long from = 0;
        if (Ranges && headers.TryGetValue("Range", out var range) && headers.GetValueOrDefault("If-Range", file.ETag) == file.ETag)
        {
            from = long.Parse(range["bytes=".Length..].TrimEnd('-'), CultureInfo.InvariantCulture);
            await HeadAsync(stream, 206, "application/octet-stream", file.Bytes.Length - from, $"ETag: {file.ETag}\r\nContent-Range: bytes {from}-{file.Bytes.Length - 1}/{file.Bytes.Length}\r\n");
        }
        else
        {
            await HeadAsync(stream, 200, "application/octet-stream", file.Bytes.Length, $"ETag: {file.ETag}\r\n");
        }

        long sent = 0;
        while (from < file.Bytes.Length)
        {
            if (HoldAfter is { } hold && sent >= hold)
            {
                await Release.Task.WaitAsync(_stop.Token);
            }

            if (CutAfter is { } cut && sent >= cut)
            {
                CutAfter = null;
                return;
            }

            var n = (int)Math.Min(16 * 1024, file.Bytes.Length - from);
            await stream.WriteAsync(file.Bytes.AsMemory((int)from, n), _stop.Token);
            from += n;
            sent += n;
            Interlocked.Add(ref _sent, n);
        }
    }

    private async Task HeadAsync(NetworkStream stream, int status, string? type, long length, string headers) => await stream.WriteAsync(
        Encoding.ASCII.GetBytes($"HTTP/1.1 {status} X\r\nDate: {DateTimeOffset.UtcNow:R}\r\n{(type is null ? string.Empty : $"Content-Type: {type}\r\n")}Content-Length: {length}\r\n{headers}Connection: close\r\n\r\n"),
        _stop.Token);

    public void Dispose()
    {
        _stop.Cancel();
        _listener.Stop();
    }
}

/// <summary>
/// Stand-in installers: real Windows programs with a version resource,
/// signed with certificates made for this run only. The certificates are
/// never added to a certificate store.
/// </summary>
public sealed class StandInInstallers : IDisposable
{
    /// <summary>
    /// The stand-in writes how it was started into ran.txt of the folder
    /// /D= names. There, hold.txt keeps it running and result.txt is what it
    /// reports in result.ini next to itself, as the real installer does.
    /// </summary>
    private const string Code = """
        using System;
        using System.IO;
        using System.Reflection;
        using System.Threading;
        [assembly: AssemblyProduct("@PRODUCT@")]
        [assembly: AssemblyInformationalVersion("@VERSION@")]
        [assembly: AssemblyVersion("0.1.0.0")]
        static class Program
        {
            static int Main()
            {
                string line = Environment.CommandLine;
                string target = line.Substring(line.LastIndexOf("/D=") + 3);
                string self = Path.GetDirectoryName(Assembly.GetExecutingAssembly().Location);
                File.WriteAllText(Path.Combine(target, "ran.tmp"), line);
                File.Move(Path.Combine(target, "ran.tmp"), Path.Combine(target, "ran.txt"));
                while (File.Exists(Path.Combine(target, "hold.txt"))) Thread.Sleep(50);
                string result = Path.Combine(target, "result.txt");
                if (File.Exists(result)) File.Copy(result, Path.Combine(self, "result.ini"), true);
                return 0;
            }
        }
        """;

    private readonly string _work = Directory.CreateTempSubdirectory("andruna-standin-").FullName;

    public StandInInstallers()
    {
        (Signer, var ours) = NewCertificate(_work, "ours");
        (_, var other) = NewCertificate(_work, "other");
        Next = Sign(Build("0.1.0-alpha.4"), ours);
        Newer = Sign(Build("0.1.0-alpha.5"), ours);
        Rebuilt = Sign(Build("0.1.0-alpha.4"), ours);
        Old = Sign(Build("0.1.0-alpha.2"), ours);
        OtherProduct = Sign(Build("0.1.0-alpha.4", "Something else"), ours);
        OtherSigner = Sign(Build("0.1.0-alpha.4"), other);
        Unsigned = Build("0.1.0-alpha.4");
    }

    public PinnedSigner Signer { get; }

    /// <summary>0.1.0-alpha.4, signed with the pinned certificate.</summary>
    public byte[] Next { get; }

    /// <summary>0.1.0-alpha.5, signed with the pinned certificate.</summary>
    public byte[] Newer { get; }

    /// <summary>0.1.0-alpha.4 again, with other content.</summary>
    public byte[] Rebuilt { get; }

    public byte[] Old { get; }

    public byte[] OtherProduct { get; }

    public byte[] OtherSigner { get; }

    public byte[] Unsigned { get; }

    /// <summary>One changed byte in the middle of the signed content.</summary>
    public byte[] Tampered
    {
        get
        {
            var copy = (byte[])Next.Clone();
            copy[copy.Length / 2] ^= 1;
            return copy;
        }
    }

    private byte[] Build(string version, string product = "Andruna")
    {
        var source = Path.Combine(_work, "standin.cs");
        var filler = Path.Combine(_work, "filler.bin");
        var exe = Path.Combine(_work, Guid.NewGuid().ToString("N") + ".exe");
        File.WriteAllText(source, Code.Replace("@PRODUCT@", product, StringComparison.Ordinal).Replace("@VERSION@", version, StringComparison.Ordinal));
        File.WriteAllBytes(filler, RandomNumberGenerator.GetBytes(3 * 1024 * 1024));

        // The compiler that is part of Windows: it makes one small program that needs nothing else.
        var compiler = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Windows), "Microsoft.NET", "Framework64", "v4.0.30319", "csc.exe");
        Run(compiler, "/nologo", "/target:winexe", "/platform:anycpu", $"/resource:{filler}", $"/out:{exe}", source);
        return File.ReadAllBytes(exe);
    }

    /// <summary>A code signing certificate for this run, as a file with the password "test".</summary>
    internal static (PinnedSigner Signer, string Pfx) NewCertificate(string folder, string name)
    {
        using var key = RSA.Create(2048);
        var request = new CertificateRequest($"CN=Andruna test {name}", key, HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1);
        request.CertificateExtensions.Add(new X509EnhancedKeyUsageExtension([new Oid("1.3.6.1.5.5.7.3.3")], false));
        using var certificate = request.CreateSelfSigned(DateTimeOffset.UtcNow.AddDays(-1), DateTimeOffset.UtcNow.AddDays(2));
        var pfx = Path.Combine(folder, name + ".pfx");
        File.WriteAllBytes(pfx, certificate.Export(X509ContentType.Pfx, "test"));
        return (new PinnedSigner(certificate.Thumbprint, Convert.ToHexString(SHA256.HashData(certificate.RawData))), pfx);
    }

    private byte[] Sign(byte[] installer, string pfx)
    {
        var exe = Path.Combine(_work, Guid.NewGuid().ToString("N") + ".exe");
        File.WriteAllBytes(exe, installer);
        Run(SignTool(), "sign", "/q", "/f", pfx, "/p", "test", "/fd", "sha256", exe);
        return File.ReadAllBytes(exe);
    }

    /// <summary>signtool from the package the manager builds with, else from the Windows SDK.</summary>
    internal static string SignTool()
    {
        var packages = Environment.GetEnvironmentVariable("NUGET_PACKAGES")
            ?? Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), ".nuget", "packages");
        var kits = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFilesX86), "Windows Kits", "10", "bin");
        return new[] { Path.Combine(packages, "microsoft.windows.sdk.buildtools"), kits }
            .Where(Directory.Exists)
            .SelectMany(d => Directory.EnumerateFiles(d, "signtool.exe", SearchOption.AllDirectories))
            .Where(f => f.Contains(@"\x64\", StringComparison.OrdinalIgnoreCase))
            .OrderDescending(StringComparer.OrdinalIgnoreCase)
            .FirstOrDefault() ?? throw new FileNotFoundException("no signtool.exe: restore ui/src/Andruna.Manager or install the Windows SDK");
    }

    internal static void Run(string program, params string[] arguments)
    {
        using var p = Process.Start(new ProcessStartInfo(program, arguments) { CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true })!;
        var output = p.StandardOutput.ReadToEndAsync();
        var error = p.StandardError.ReadToEnd();
        p.WaitForExit();
        Assert.True(p.ExitCode == 0, $"{program}: {output.Result}{error}");
    }

    public void Dispose()
    {
        try
        {
            Directory.Delete(_work, recursive: true);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
        }
    }
}

/// <summary>A clock the test moves.</summary>
internal sealed class TestClock : TimeProvider
{
    public DateTimeOffset Now { get; set; } = new(2026, 12, 10, 12, 0, 0, TimeSpan.Zero);

    public override DateTimeOffset GetUtcNow() => Now;
}

/// <summary>The program around the updater, as a test sets it.</summary>
internal sealed class TestHost : IUpdateHost
{
    public bool AutoCheck { get; set; } = true;

    public bool AutoInstall { get; set; } = true;

    public bool IsMetered { get; set; }

    public bool CanAsk { get; set; } = true;

    public bool IsOpen { get; set; }

    public bool IsInstallingApp { get; set; }

    public bool IsShuttingDown { get; set; }

    public List<string> AskedToDownload { get; } = [];

    public List<string> AskedToInstall { get; } = [];

    public int Exits { get; private set; }

    public void AskDownload(UpdateRelease release) => AskedToDownload.Add(release.Version);

    public void AskInstall(UpdateRelease release) => AskedToInstall.Add(release.Version);

    public void ExitForInstaller() => Exits++;
}

/// <summary>The running apps, as a test sets them.</summary>
internal sealed class TestWork : IRunningWork
{
    public WorkSnapshot Now { get; set; } = WorkSnapshot.None;

    public int Closed { get; private set; }

    public WorkSnapshot Look() => Now;

    public Task CloseWindowsAsync(TimeSpan limit, CancellationToken cancel)
    {
        Closed++;
        Now = WorkSnapshot.None;
        return Task.CompletedTask;
    }
}

/// <summary>
/// The test assembly run as a program of its own: a process with the real
/// updater that a test can end at any point, as a crash or a sign-out does.
/// </summary>
internal static class Program
{
    private static async Task<int> Main(string[] args)
    {
        if (args is not ["download-update", var releases, var downloads, var folder, var install])
        {
            return 2;
        }

        var host = new AgreeingHost();
        var options = new UpdateOptions(new UpdateSource(new Uri(releases), downloads, []), new UpdateFolder(folder), "0.1.0-alpha.3", "x64", install);
        using var http = UpdateHttp.NewHttpClient();
        using var service = new UpdateService(options, new UpdateHttp(http), host, new TestWork());
        host.Service = service;
        await service.RunAsync(new CancellationTokenSource(TimeSpan.FromMinutes(2)).Token);
        return 0;
    }

    /// <summary>A user who chooses Download.</summary>
    private sealed class AgreeingHost : IUpdateHost
    {
        public UpdateService? Service { get; set; }

        public bool AutoCheck => true;

        public bool AutoInstall => true;

        public bool IsMetered => false;

        public bool CanAsk => true;

        public bool IsOpen => true;

        public bool IsInstallingApp => false;

        public bool IsShuttingDown => false;

        public void AskDownload(UpdateRelease release) => _ = Service!.DownloadAsync(release, allowMetered: false);

        public void AskInstall(UpdateRelease release)
        {
        }

        public void ExitForInstaller()
        {
        }
    }
}
