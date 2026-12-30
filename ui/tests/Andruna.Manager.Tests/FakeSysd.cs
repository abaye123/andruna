using System.Buffers.Binary;
using System.IO.Pipes;
using System.Text;
using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Tests;

/// <summary>
/// Test-only stand-in for andruna-sysd: a real named pipe server speaking the
/// binary protocol of crates/andruna-ipc, so the production client code runs
/// unchanged against it. Each connection is served until the client closes
/// it, as sysd does.
/// </summary>
internal sealed class FakeSysd : IAsyncDisposable
{
    private readonly CancellationTokenSource _stop = new();
    private readonly Task _loop;
    private int _connections;

    /// <param name="handler">
    /// Maps (request id, request) to the raw response payload (header and
    /// body); null closes the connection without an answer.
    /// </param>
    public FakeSysd(Func<uint, SysdRequest, byte[]?> handler, string? pipeName = null)
    {
        PipeName = pipeName ?? "andruna-test-" + Guid.NewGuid().ToString("N");
        Handler = handler;
        // The first pipe instance exists before the constructor returns, so
        // a client made right after never races the accept loop, which may
        // start late on a busy thread pool.
        var first = CreateInstance();
        _loop = Task.Run(() => RunAsync(first));
    }

    public string PipeName { get; }

    public Func<uint, SysdRequest, byte[]?> Handler { get; set; }

    /// <summary>Connections accepted so far.</summary>
    public int Connections => Volatile.Read(ref _connections);

    /// <summary>A sysd that answers every request like the real one with no packages installed.</summary>
    public static FakeSysd Running(params string[] packages) => new((id, req) => Answer(id, req, packages));

    /// <summary>The same as <see cref="Running"/> on a given pipe name.</summary>
    public static FakeSysd RunningOn(string pipeName) => new((id, req) => Answer(id, req, []), pipeName);

    public static byte[] Answer(uint id, SysdRequest req, IReadOnlyList<string> packages) => req.Kind switch
    {
        SysdWire.Kind.Ping => TestWire.Encode(new SysdResponse.Pong(SysdWire.ProtocolVersion), id),
        SysdWire.Kind.Status => TestWire.Encode(new SysdResponse.StatusReply(new SysdStatus(4321, 61_000, 1, 0, 30_000, "0.1.0")), id),
        SysdWire.Kind.ListPackages => TestWire.Encode(new SysdResponse.Packages(packages), id),
        SysdWire.Kind.StartPackage => TestWire.Encode(new SysdResponse.Error(SysdErrorCode.NotInstalled, $"package `{req.Package}` is not installed"), id),
        SysdWire.Kind.FocusWindow => TestWire.Encode(new SysdResponse.Error(SysdErrorCode.NotRunning, "not running"), id),
        _ => TestWire.Encode(new SysdResponse.Error(SysdErrorCode.UnknownRequest, "unknown request"), id),
    };

    // Long limits: the waits of a fake hold pool threads, and a busy build
    // machine can take seconds to find another one for an answer.
    public SysdClient Client() => new(PipeName, TimeSpan.FromSeconds(20), TimeSpan.FromSeconds(20));

    public async ValueTask DisposeAsync()
    {
        _stop.Cancel();
        try
        {
            await _loop;
        }
        catch (OperationCanceledException)
        {
        }
    }

    private NamedPipeServerStream CreateInstance() => new(
        PipeName, PipeDirection.InOut, NamedPipeServerStream.MaxAllowedServerInstances,
        PipeTransmissionMode.Byte, PipeOptions.Asynchronous | PipeOptions.CurrentUserOnly);

    private async Task RunAsync(NamedPipeServerStream first)
    {
        var clients = new List<Task>();
        var next = first;
        try
        {
            while (!_stop.IsCancellationRequested)
            {
                var server = next ?? CreateInstance();
                next = null;
                try
                {
                    await server.WaitForConnectionAsync(_stop.Token);
                }
                catch (OperationCanceledException)
                {
                    await server.DisposeAsync();
                    return;
                }

                Interlocked.Increment(ref _connections);
                clients.Add(Task.Run(() => ServeAsync(server)));
            }
        }
        finally
        {
            next?.Dispose();
            await Task.WhenAll(clients);
        }
    }

    private async Task ServeAsync(NamedPipeServerStream server)
    {
        await using (server)
        {
            try
            {
                while (true)
                {
                    var payload = await SysdWire.ReadFrameAsync(server, _stop.Token);
                    var (id, request) = TestWire.DecodeRequest(payload);
                    var response = Handler(id, request);
                    if (response is null)
                    {
                        return;
                    }

                    await TestWire.WriteRawFrameAsync(server, response, _stop.Token);
                }
            }
            catch (Exception e) when (e is OperationCanceledException or IOException or SysdProtocolException)
            {
                // The client went away or the test is over.
            }
        }
    }
}

/// <summary>
/// Test-only encoder of responses and decoder of requests: the server half of
/// the codec, which the manager does not need. Checked against the golden
/// payloads of crates/andruna-ipc.
/// </summary>
internal static class TestWire
{
    public static byte[] Encode(SysdResponse response, uint id)
    {
        var body = new List<byte>();
        void U16(ushort v) => body.AddRange(BitConverter.GetBytes(v));
        void U32(uint v) => body.AddRange(BitConverter.GetBytes(v));
        void U64(ulong v) => body.AddRange(BitConverter.GetBytes(v));
        void Str(string s)
        {
            var b = Encoding.UTF8.GetBytes(s);
            U16((ushort)b.Length);
            body.AddRange(b);
        }

        void Strs(IReadOnlyList<string> list)
        {
            U32((uint)list.Count);
            foreach (var s in list)
            {
                Str(s);
            }
        }

        ushort kind;
        switch (response)
        {
            case SysdResponse.Pong p:
                kind = SysdWire.Kind.Pong;
                U16(p.Protocol);
                break;
            case SysdResponse.StatusReply { Status: var s }:
                kind = SysdWire.Kind.StatusReply;
                U32(s.Pid);
                U64(s.UptimeMs);
                U32(s.Connections);
                U32(s.Hosts);
                U64(s.IdleTimeoutMs);
                Str(s.Version);
                break;
            case SysdResponse.Started s:
                kind = SysdWire.Kind.Started;
                U32(s.HostPid);
                body.Add(s.AlreadyRunning ? (byte)1 : (byte)0);
                break;
            case SysdResponse.Focused:
                kind = SysdWire.Kind.Focused;
                break;
            case SysdResponse.Packages p:
                kind = SysdWire.Kind.Packages;
                U32((uint)p.Names.Count);
                foreach (var n in p.Names)
                {
                    Str(n);
                }

                break;
            case SysdResponse.Details { Value: var d }:
                kind = SysdWire.Kind.PackageDetails;
                Str(d.Package);
                U64(d.VersionCode);
                Str(d.VersionName);
                Str(d.Label);
                U32(d.MinSdk);
                U32(d.TargetSdk);
                Str(d.SignerSha256);
                body.Add(d.SignatureScheme);
                Strs(d.Permissions);
                Strs(d.NativeAbis);
                Str(d.SelectedAbi);
                U64(d.InstalledVersionCode);
                Str(d.IconPngPath);
                Strs(d.Links);
                U64(d.NewerDataVersionCode);
                Str(d.NewerDataVersionName);
                break;
            case SysdResponse.Installed { Value: var o }:
                kind = SysdWire.Kind.Installed;
                Str(o.Package);
                U64(o.VersionCode);
                Str(o.VersionName);
                body.Add(o.Updated ? (byte)1 : (byte)0);
                body.Add((byte)o.Compile);
                Str(o.CompileMessage);
                U32(o.Shortcuts);
                break;
            case SysdResponse.Uninstalled:
                kind = SysdWire.Kind.Uninstalled;
                break;
            case SysdResponse.DataCleared { FreedBytes: var freed }:
                kind = SysdWire.Kind.DataCleared;
                U64(freed);
                break;
            case SysdResponse.PackageInfos { Value: var infos }:
                kind = SysdWire.Kind.PackageInfos;
                U32((uint)infos.Count);
                foreach (var i in infos)
                {
                    Str(i.Package);
                    Str(i.Label);
                    U64(i.VersionCode);
                    Str(i.VersionName);
                    Str(i.IconIcoPath);
                    Str(i.IconPngPath);
                    Strs(i.LauncherActivities);
                    U64(i.InstalledMs);
                    U64(i.SizeBytes);
                    Str(i.AppUserModelId);
                }

                break;
            case SysdResponse.Events { Value: var batch }:
                kind = SysdWire.Kind.Events;
                U64(batch.Epoch);
                U64(batch.Next);
                body.Add(batch.Missed ? (byte)1 : (byte)0);
                U32((uint)batch.Events.Count);
                foreach (var e in batch.Events)
                {
                    var outer = body;
                    body = [];
                    ushort type;
                    switch (e)
                    {
                        case SysdEvent.NotificationPosted n:
                            type = SysdWire.EventType.NotificationPosted;
                            Str(n.Package);
                            U32((uint)n.Id);
                            Str(n.Tag);
                            Str(n.Channel);
                            Str(n.Title);
                            Str(n.Text);
                            // As sysd writes them (ADR 0096).
                            body.Add(n.Importance);
                            Str(n.Activity);
                            var icon = n.Icon?.Bytes ?? [];
                            U32((uint)icon.Length);
                            body.AddRange(icon);
                            Str(n.SubText);
                            var picture = n.Picture?.Bytes ?? [];
                            U32((uint)picture.Length);
                            body.AddRange(picture);
                            var progress = n.Progress is null ? 0xFFFF : n.Progress.Value is { } part ? (int)Math.Round(part * 1000) : 0xFFFE;
                            body.Add((byte)progress);
                            body.Add((byte)(progress >> 8));
                            body.Add(n.AlertOnce ? (byte)1 : (byte)0);
                            body.Add((byte)n.Actions.Count);
                            foreach (var a in n.Actions)
                            {
                                body.Add(a.Index);
                                U32(a.Key);
                                Str(a.Title);
                                body.Add(a.Reply is null ? (byte)0 : (byte)1);
                                Str(a.Reply ?? string.Empty);
                            }

                            break;
                        case SysdEvent.NotificationRemoved r:
                            type = SysdWire.EventType.NotificationRemoved;
                            Str(r.Package);
                            U32((uint)r.Id);
                            Str(r.Tag);
                            break;
                        case SysdEvent.AppCrashed c:
                            type = SysdWire.EventType.AppCrashed;
                            Str(c.Package);
                            U32(c.Pid);
                            U32(c.ExitCode);
                            Str(c.Reason);
                            break;
                        case SysdEvent.MicrophoneInUse m:
                            type = SysdWire.EventType.MicrophoneInUse;
                            Str(m.Package);
                            body.Add(m.Active ? (byte)1 : (byte)0);
                            break;
                        case SysdEvent.MicrophoneBlocked m:
                            type = SysdWire.EventType.MicrophoneBlocked;
                            Str(m.Package);
                            break;
                        case SysdEvent.Unknown u:
                            type = u.Type;
                            break;
                        default:
                            throw new ArgumentException(e.GetType().Name);
                    }

                    var eventBody = body;
                    body = outer;
                    U64(e.Seq);
                    U64(e.TimeMs);
                    U16(type);
                    U32((uint)eventBody.Count);
                    body.AddRange(eventBody);
                }

                break;
            case SysdResponse.MissingFunctions { Value: var m }:
                kind = SysdWire.Kind.MissingFunctions;
                U64(m.UpdatedMs);
                U32((uint)m.Entries.Count);
                foreach (var e in m.Entries)
                {
                    Str(e.Name);
                    U64(e.Calls);
                }

                break;
            case SysdResponse.Reported:
                kind = SysdWire.Kind.Reported;
                break;
            case SysdResponse.Dialogs { Value: var batch }:
                kind = SysdWire.Kind.Dialogs;
                U32((uint)batch.Cancelled.Count);
                foreach (var c in batch.Cancelled)
                {
                    U64(c);
                }

                body.Add(batch.Dialog is null ? (byte)0 : (byte)1);
                if (batch.Dialog is { } dialog)
                {
                    U64(dialog.Id);
                    Str(dialog.Package);
                    Str(dialog.Label);
                    Str(dialog.IconPngPath);
                    body.AddRange(DialogBody(dialog.Body));
                }

                break;
            case SysdResponse.DialogShownNoted:
                kind = SysdWire.Kind.DialogShownNoted;
                break;
            case SysdResponse.DialogFinished:
                kind = SysdWire.Kind.DialogFinished;
                break;
            case SysdResponse.DialogResult { Value: var o }:
                kind = SysdWire.Kind.DialogResult;
                U16(o.Choice);
                U64(o.ShownUs);
                break;
            case SysdResponse.PickResult { Value: var p }:
                kind = SysdWire.Kind.PickResult;
                U64(p.ShownUs);
                U32((uint)p.Documents.Count);
                foreach (var d in p.Documents)
                {
                    Str(d.Uri);
                    Str(d.DisplayName);
                    Str(d.MimeType);
                    U64(d.Size);
                }

                break;
            case SysdResponse.Location { Value: var l }:
                kind = SysdWire.Kind.LocationSettings;
                body.Add((byte)l.Windows);
                body.Add(l.Gnss ? (byte)1 : (byte)0);
                foreach (var m in new[] { l.App, l.All })
                {
                    body.Add(m is null ? (byte)0 : (byte)1);
                    if (m is not null)
                    {
                        U32(unchecked((uint)m.LatitudeE7));
                        U32(unchecked((uint)m.LongitudeE7));
                        U32(m.AccuracyM);
                        Str(m.Label);
                    }
                }

                body.Add((byte)l.Uses);
                break;
            case SysdResponse.ManualLocationSet:
                kind = SysdWire.Kind.ManualLocationSet;
                break;
            case SysdResponse.InstallBegun b:
                kind = SysdWire.Kind.InstallBegun;
                U64(b.Install);
                break;
            case SysdResponse.Progress { Value: var p }:
                kind = SysdWire.Kind.InstallProgress;
                U32(p.Sequence);
                body.Add((byte)p.Stage);
                U64(p.Done);
                U64(p.Total);
                body.Add(p.Cancellable ? (byte)1 : (byte)0);
                break;
            case SysdResponse.InstallCancelNoted c:
                kind = SysdWire.Kind.InstallCancelNoted;
                body.Add(c.Cancelling ? (byte)1 : (byte)0);
                break;
            case SysdResponse.InstallerSource { Value: var src }:
                kind = SysdWire.Kind.InstallerSource;
                body.Add((byte)src.Choice);
                body.Add(src.Listed ? (byte)1 : (byte)0);
                U64(src.VersionCode);
                Str(src.Signers);
                break;
            case SysdResponse.DesktopShortcut { Value: var shortcut }:
                kind = SysdWire.Kind.DesktopShortcut;
                body.Add(shortcut.Available ? (byte)1 : (byte)0);
                body.Add(shortcut.Present ? (byte)1 : (byte)0);
                break;
            case SysdResponse.AppNetwork { Value: var net }:
                kind = SysdWire.Kind.AppNetwork;
                body.Add((byte)net.Mode);
                Str(net.Host);
                body.Add((byte)net.Port);
                body.Add((byte)(net.Port >> 8));
                Str(net.User);
                body.Add(net.HasPassword ? (byte)1 : (byte)0);
                Str(net.Adapter);
                Str(net.AdapterName);
                body.Add(net.FallBack ? (byte)1 : (byte)0);
                body.Add(net.Connected ? (byte)1 : (byte)0);
                U32((uint)net.Adapters.Count);
                foreach (var a in net.Adapters)
                {
                    Str(a.Id);
                    Str(a.Name);
                }

                body.Add((byte)net.Kind);
                body.Add(net.All ? (byte)1 : (byte)0);
                break;
            case SysdResponse.SiteLinks { Value: var sites }:
                kind = SysdWire.Kind.SiteLinks;
                body.Add(sites.On ? (byte)1 : (byte)0);
                body.Add(sites.Checking ? (byte)1 : (byte)0);
                U32((uint)sites.Links.Count);
                foreach (var l in sites.Links)
                {
                    Str(l.Host);
                    body.Add((byte)l.State);
                }

                break;
            case SysdResponse.AppLinks { Value: var links }:
                kind = SysdWire.Kind.AppLinks;
                body.Add((byte)links.Choice);
                U32((uint)links.Links.Count);
                foreach (var l in links.Links)
                {
                    Str(l.Scheme);
                    body.Add((byte)l.State);
                }

                break;
            case SysdResponse.RunningApps { Apps: var apps }:
                kind = SysdWire.Kind.RunningApps;
                U32((uint)apps.Count);
                foreach (var a in apps)
                {
                    Str(a.Package);
                    body.Add((byte)a.State);
                }

                break;
            case SysdResponse.Permissions { Value: var settings }:
                kind = SysdWire.Kind.Permissions;
                U32((uint)settings.Count);
                foreach (var s in settings)
                {
                    Str(s.Name);
                    body.Add((byte)s.State);
                }

                break;
            case SysdResponse.GoogleAccount { Value: var g }:
                kind = SysdWire.Kind.GoogleAccount;
                U32(g.Sequence);
                body.Add((byte)g.Tier);
                body.Add((byte)g.SignIn);
                body.Add((byte)g.Outcome);
                Str(g.Email);
                var avatar = g.Avatar?.Bytes ?? [];
                U32((uint)avatar.Length);
                body.AddRange(avatar);
                Str(g.Message);
                break;
            case SysdResponse.Passwords { Value: var p }:
                kind = SysdWire.Kind.Passwords;
                body.Add(p.Enabled ? (byte)1 : (byte)0);
                body.Add(p.Hello);
                void Owner(PasswordOwner o)
                {
                    U64(o.Id);
                    Str(o.Package);
                    Str(o.Label);
                    Str(o.IconPngPath);
                    body.Add((byte)o.App);
                }

                U32((uint)p.Entries.Count);
                foreach (var s in p.Entries)
                {
                    Owner(s.Owner);
                    var user = Encoding.UTF8.GetBytes(s.User);
                    U32((uint)user.Length);
                    body.AddRange(user);
                    U64(s.UpdatedMs);
                }

                U32((uint)p.Never.Count);
                foreach (var o in p.Never)
                {
                    Owner(o);
                }

                break;
            case SysdResponse.PasswordsChanged:
                kind = SysdWire.Kind.PasswordsChanged;
                break;
            case SysdResponse.BackupPossible:
                kind = SysdWire.Kind.BackupPossible;
                break;
            case SysdResponse.BackupBegun b:
                kind = SysdWire.Kind.BackupBegun;
                U64(b.Job);
                break;
            case SysdResponse.BackupProgressed { Value: var bp }:
                kind = SysdWire.Kind.BackupProgress;
                U32(bp.Sequence);
                body.Add((byte)bp.Stage);
                U64(bp.Done);
                U64(bp.Total);
                body.Add(bp.Cancellable ? (byte)1 : (byte)0);
                break;
            case SysdResponse.AppDataSaved b:
                kind = SysdWire.Kind.AppDataSaved;
                U64(b.Files);
                U64(b.Bytes);
                U64(b.FileSize);
                U64(b.LeftOut);
                break;
            case SysdResponse.AppDataRestored b:
                kind = SysdWire.Kind.AppDataRestored;
                U64(b.Files);
                U64(b.Bytes);
                body.Add((byte)b.Keys);
                U32(b.MissingKeys);
                break;
            case SysdResponse.BackupCancelNoted b:
                kind = SysdWire.Kind.BackupCancelNoted;
                body.Add(b.Cancelling ? (byte)1 : (byte)0);
                break;
            case SysdResponse.PasswordRevealed r:
                kind = SysdWire.Kind.PasswordRevealed;
                var secret = Encoding.UTF8.GetBytes(r.Password);
                U32((uint)secret.Length);
                body.AddRange(secret);
                break;
            case SysdResponse.Accounts a:
                kind = SysdWire.Kind.Accounts;
                U32((uint)a.Entries.Count);
                void App(AccountApp app)
                {
                    Str(app.Package);
                    Str(app.Label);
                    Str(app.IconPngPath);
                }

                foreach (var e in a.Entries)
                {
                    Str(e.Account.Name);
                    Str(e.Account.Type);
                    App(e.App);
                    U32((uint)e.SeenBy.Count);
                    foreach (var s in e.SeenBy)
                    {
                        App(s);
                    }
                }

                break;
            case SysdResponse.AccountsChanged:
                kind = SysdWire.Kind.AccountsChanged;
                break;
            case SysdResponse.PasswordNotVerified n:
                kind = SysdWire.Kind.PasswordNotVerified;
                body.Add(n.Outcome);
                break;
            case SysdResponse.Error e:
                kind = SysdWire.Kind.Error;
                U16((ushort)e.Code);
                Str(e.Message);
                break;
            default:
                throw new ArgumentException(response.GetType().Name);
        }

        return Header(SysdWire.ProtocolVersion, kind, id).Concat(body).ToArray();
    }

    /// <summary>A dialog body as sysd writes it: type, length, fields.</summary>
    public static byte[] DialogBody(DialogBody dialog)
    {
        var b = new List<byte>();
        void Str(string s)
        {
            var bytes = Encoding.UTF8.GetBytes(s);
            b.AddRange(BitConverter.GetBytes((ushort)bytes.Length));
            b.AddRange(bytes);
        }

        void Install(DialogBody.Install i)
        {
            Str(i.Package);
            Str(i.Label);
            Str(i.IconPngPath);
            Str(i.VersionName);
            b.AddRange(BitConverter.GetBytes(i.VersionCode));
            Str(i.InstalledVersionName);
            b.AddRange(BitConverter.GetBytes(i.InstalledVersionCode));
            foreach (var list in new[] { i.Permissions, i.NewPermissions })
            {
                b.AddRange(BitConverter.GetBytes((uint)list.Count));
                foreach (var s in list)
                {
                    Str(s);
                }
            }

            b.AddRange(BitConverter.GetBytes(i.NewerDataVersionCode));
            Str(i.NewerDataVersionName);
        }

        ushort type;
        switch (dialog)
        {
            case DialogBody.Permission p:
                type = SysdWire.DialogType.Permission;
                Str(p.Group);
                b.AddRange(BitConverter.GetBytes((uint)p.Permissions.Count));
                foreach (var s in p.Permissions)
                {
                    Str(s);
                }

                b.Add(p.OneTime ? (byte)1 : (byte)0);
                b.Add((byte)p.WindowsLocation);
                break;
            case DialogBody.Crash c:
                type = SysdWire.DialogType.Crash;
                b.AddRange(BitConverter.GetBytes(c.Pid));
                b.AddRange(BitConverter.GetBytes(c.ExitCode));
                Str(c.Reason);
                if (c.Closed || c.NotOpened || c.Details.Length > 0)
                {
                    b.Add(c.Closed ? (byte)1 : (byte)0);
                }

                if (c.NotOpened || c.Details.Length > 0)
                {
                    Str(c.Details);
                }

                if (c.NotOpened)
                {
                    b.Add(1);
                }

                break;
            case DialogBody.FilePicker f:
                type = SysdWire.DialogType.FilePicker;
                b.Add((byte)f.Mode);
                foreach (var list in new[] { f.MimeTypes, f.Patterns })
                {
                    b.AddRange(BitConverter.GetBytes((uint)list.Count));
                    foreach (var s in list)
                    {
                        Str(s);
                    }
                }

                b.Add(f.Multiple ? (byte)1 : (byte)0);
                Str(f.SuggestedName);
                Str(f.InitialDir);
                break;
            case DialogBody.CameraSource cs:
                type = SysdWire.DialogType.CameraSource;
                Str(cs.Camera);
                break;
            case DialogBody.Chooser c:
                type = SysdWire.DialogType.Chooser;
                Str(c.Title);
                b.Add(c.OfferAlways ? (byte)1 : (byte)0);
                b.AddRange(BitConverter.GetBytes((uint)c.Targets.Count));
                foreach (var t in c.Targets)
                {
                    foreach (var s in new[] { t.Package, t.Activity, t.Label, t.Detail, t.IconPngPath })
                    {
                        Str(s);
                    }
                }

                break;
            case DialogBody.Accounts a:
                type = SysdWire.DialogType.Accounts;
                foreach (var list in new[] { a.Names, a.Apps })
                {
                    b.AddRange(BitConverter.GetBytes((uint)list.Count));
                    foreach (var s in list)
                    {
                        Str(s);
                    }
                }

                break;
            case DialogBody.AccountAccess a:
                type = SysdWire.DialogType.AccountAccess;
                Str(a.Account);
                Str(a.App);
                break;
            case DialogBody.MediaRequest m:
                type = SysdWire.DialogType.MediaRequest;
                b.Add((byte)m.Action);
                b.AddRange(BitConverter.GetBytes(m.Count));
                b.AddRange(BitConverter.GetBytes((uint)m.Names.Count));
                foreach (var s in m.Names)
                {
                    Str(s);
                }

                break;
            case DialogBody.TakePicture t:
                type = SysdWire.DialogType.TakePicture;
                Str(t.Folder);
                b.Add(t.Image ? (byte)1 : (byte)0);
                break;
            case DialogBody.FrameImage f:
                type = SysdWire.DialogType.FrameImage;
                Str(f.Path);
                b.AddRange(BitConverter.GetBytes(f.Width));
                b.AddRange(BitConverter.GetBytes(f.Height));
                break;
            case DialogBody.SignInOffer o:
                type = SysdWire.DialogType.SignInOffer;
                b.AddRange(BitConverter.GetBytes(o.Left));
                b.AddRange(BitConverter.GetBytes(o.Top));
                b.AddRange(BitConverter.GetBytes(o.Width));
                b.AddRange(BitConverter.GetBytes(o.Height));
                b.Add(o.RightToLeft ? (byte)1 : (byte)0);
                b.AddRange(BitConverter.GetBytes((uint)o.Users.Count));
                foreach (var s in o.Users)
                {
                    Str(s);
                }

                break;
            case DialogBody.WifiJoin j:
                type = SysdWire.DialogType.WifiJoin;
                b.AddRange(BitConverter.GetBytes((uint)j.Networks.Count));
                foreach (var n in j.Networks)
                {
                    Str(n.Name);
                    b.Add(n.Secured ? (byte)1 : (byte)0);
                    b.Add(n.Bars);
                }

                b.Add(j.Leaves ? (byte)1 : (byte)0);
                break;
            case DialogBody.SavePassword s:
                type = SysdWire.DialogType.SavePassword;
                Str(s.User);
                b.Add(s.Update ? (byte)1 : (byte)0);
                break;
            case DialogBody.Install i:
                type = SysdWire.DialogType.Install;
                Install(i);
                break;
            case DialogBody.InstallSet set:
                type = SysdWire.DialogType.InstallSet;
                b.AddRange(BitConverter.GetBytes((uint)set.Apps.Count));
                foreach (var app in set.Apps)
                {
                    Install(app);
                }

                break;
            case DialogBody.Uninstall un:
                type = SysdWire.DialogType.Uninstall;
                Str(un.Package);
                Str(un.Label);
                Str(un.IconPngPath);
                break;
            case DialogBody.InstallFailed f:
                type = SysdWire.DialogType.InstallFailed;
                Str(f.Package);
                Str(f.Label);
                Str(f.IconPngPath);
                b.AddRange(BitConverter.GetBytes(f.Status));
                break;
            case DialogBody.Unknown u:
                type = u.Type;
                break;
            default:
                throw new ArgumentException(dialog.GetType().Name);
        }

        return [.. BitConverter.GetBytes(type), .. BitConverter.GetBytes((uint)b.Count), .. b];
    }

    public static byte[] Header(ushort version, ushort kind, uint id)
    {
        var h = new byte[SysdWire.HeaderLength];
        BinaryPrimitives.WriteUInt16LittleEndian(h, version);
        BinaryPrimitives.WriteUInt16LittleEndian(h.AsSpan(2), kind);
        BinaryPrimitives.WriteUInt32LittleEndian(h.AsSpan(4), id);
        return h;
    }

    public static (uint Id, SysdRequest Request) DecodeRequest(byte[] payload)
    {
        var version = BinaryPrimitives.ReadUInt16LittleEndian(payload);
        var kind = BinaryPrimitives.ReadUInt16LittleEndian(payload.AsSpan(2));
        var id = BinaryPrimitives.ReadUInt32LittleEndian(payload.AsSpan(4));
        if (version != SysdWire.ProtocolVersion)
        {
            throw new SysdProtocolException($"version {version}");
        }

        var at = SysdWire.HeaderLength;
        string Str()
        {
            var n = BinaryPrimitives.ReadUInt16LittleEndian(payload.AsSpan(at));
            var s = Encoding.UTF8.GetString(payload, at + 2, n);
            at += 2 + n;
            return s;
        }

        uint U32()
        {
            var v = BinaryPrimitives.ReadUInt32LittleEndian(payload.AsSpan(at));
            at += 4;
            return v;
        }

        ulong U64()
        {
            var v = BinaryPrimitives.ReadUInt64LittleEndian(payload.AsSpan(at));
            at += 8;
            return v;
        }

        byte[] Blob()
        {
            var n = (int)U32();
            at += n;
            return payload[(at - n)..at];
        }

        ushort U16()
        {
            var v = BinaryPrimitives.ReadUInt16LittleEndian(payload.AsSpan(at));
            at += 2;
            return v;
        }

        DialogBody Body()
        {
            var type = U16();
            var len = (int)U32();
            var end = at + len;
            DialogBody d = type switch
            {
                SysdWire.DialogType.Permission => new DialogBody.Permission(Str(), Strs(), payload[at++] == 1, (WindowsLocation)payload[at++]),
                SysdWire.DialogType.Crash => new DialogBody.Crash(U32(), U32(), Str(), at < end && payload[at++] == 1, at < end ? Str() : string.Empty, at < end && payload[at++] == 1),
                SysdWire.DialogType.FilePicker => new DialogBody.FilePicker((PickerMode)payload[at++], Strs(), Strs(), payload[at++] == 1, Str(), Str()),
                SysdWire.DialogType.CameraSource => new DialogBody.CameraSource(Str()),
                SysdWire.DialogType.Chooser => Chooser(),
                SysdWire.DialogType.Accounts => new DialogBody.Accounts(Strs(), Strs()),
                SysdWire.DialogType.AccountAccess => new DialogBody.AccountAccess(Str(), Str()),
                SysdWire.DialogType.MediaRequest => new DialogBody.MediaRequest((MediaAction)payload[at++], U32(), Strs()),
                SysdWire.DialogType.TakePicture => new DialogBody.TakePicture(Str(), payload[at++] == 1),
                SysdWire.DialogType.FrameImage => new DialogBody.FrameImage(Str(), U32(), U32()),
                _ => new DialogBody.Unknown(type),
            };
            at = end;
            return d;
        }

        DialogBody.Chooser Chooser()
        {
            var title = Str();
            var always = payload[at++] == 1;
            var targets = new List<ChooserTarget>();
            for (var n = U32(); n > 0; n--)
            {
                targets.Add(new ChooserTarget(Str(), Str(), Str(), Str(), Str()));
            }

            return new DialogBody.Chooser(title, targets, always);
        }

        ManualLocation? Manual() => payload[at++] == 1
            ? new ManualLocation(unchecked((int)U32()), unchecked((int)U32()), U32(), Str())
            : null;

        string Text()
        {
            var n = (int)U32();
            var s = Encoding.UTF8.GetString(payload, at, n);
            at += n;
            return s;
        }

        PasswordArguments Edit() => new() { Ids = [U64()], User = Text(), Password = payload[at++] == 1 ? Text() : null };

        List<string> Strs()
        {
            var n = U32();
            var list = new List<string>();
            for (var i = 0; i < n; i++)
            {
                list.Add(Str());
            }

            return list;
        }

        var request = kind switch
        {
            SysdWire.Kind.StartPackage or SysdWire.Kind.FocusWindow or SysdWire.Kind.GetMissingFunctions => new SysdRequest(kind, Str()),
            SysdWire.Kind.StartActivity => new SysdRequest(kind, Str()) { Activity = Str() },
            SysdWire.Kind.InspectPackage => new SysdRequest(kind) { Paths = Strs(), Locale = Str() },
            SysdWire.Kind.InstallPackage or SysdWire.Kind.BeginInstall => new SysdRequest(kind) { Paths = Strs() },
            SysdWire.Kind.BeginInstallDeletingData => new SysdRequest(kind) { Paths = Strs(), DataVersionCode = U64() },
            SysdWire.Kind.WaitInstall => new SysdRequest(kind) { InstallId = U64(), Sequence = U32(), TimeoutMs = U32() },
            SysdWire.Kind.CancelInstall => new SysdRequest(kind) { InstallId = U64() },
            SysdWire.Kind.CheckBackup => new SysdRequest(kind, Str()),
            SysdWire.Kind.SaveAppData or SysdWire.Kind.RestoreAppData => new SysdRequest(kind, Str()) { Backup = new() { Path = Str(), Password = Blob() } },
            SysdWire.Kind.WaitBackup => new SysdRequest(kind) { BackupJob = U64(), Sequence = U32(), TimeoutMs = U32() },
            SysdWire.Kind.CancelBackup => new SysdRequest(kind) { BackupJob = U64() },
            SysdWire.Kind.WaitGoogleAccount => new SysdRequest(kind) { Sequence = U32(), TimeoutMs = U32() },
            SysdWire.Kind.SetGoogleTier => new SysdRequest(kind) { Tier = (GoogleTier)payload[at++] },
            SysdWire.Kind.ListPasswords or SysdWire.Kind.ListAccounts => new SysdRequest(kind) { Locale = Str() },
            SysdWire.Kind.RemoveAccount => new SysdRequest(kind) { Account = new(Str(), Str()) },
            SysdWire.Kind.HideAccount => new SysdRequest(kind) { Account = new(Str(), Str()), Package = Str() },
            SysdWire.Kind.SetPasswordsEnabled => new SysdRequest(kind) { Passwords = new() { Enabled = payload[at++] == 1 } },
            SysdWire.Kind.RevealPassword or SysdWire.Kind.CopyPassword => new SysdRequest(kind) { Passwords = new() { Ids = [U64()], Window = U64() } },
            SysdWire.Kind.EditPassword => new SysdRequest(kind) { Passwords = Edit() },
            SysdWire.Kind.DeletePasswords => new SysdRequest(kind) { Passwords = new() { Ids = [.. Enumerable.Range(0, (int)U32()).Select(_ => U64())] } },
            SysdWire.Kind.AllowSavingPasswords => new SysdRequest(kind) { Passwords = new() { Ids = [U64()] } },
            SysdWire.Kind.GetInstallerSource => new SysdRequest(kind, Str()),
            SysdWire.Kind.SetInstallerSource => new SysdRequest(kind, Str()) { InstallerChoice = (InstallerChoice)payload[at++] },
            SysdWire.Kind.GetAppNetwork => new SysdRequest(kind, Str()),
            SysdWire.Kind.SetAppProxy => new SysdRequest(kind, Str())
            {
                Proxy = new((ProxyMode)payload[at++], Str(), (ushort)(payload[at++] | (payload[at++] << 8)), Str(), payload[at++] == 1 ? Str() : null, (ProxyKind)payload[at++], payload[at++] == 1),
            },
            SysdWire.Kind.SetAppAdapter => new SysdRequest(kind, Str()) { Adapter = Str(), Allowed = payload[at++] == 1 },
            SysdWire.Kind.GetSiteLinks or SysdWire.Kind.CheckSiteLinks => new SysdRequest(kind, Str()),
            SysdWire.Kind.SetDesktopShortcut or SysdWire.Kind.SetSiteLinks => new SysdRequest(kind, Str()) { Allowed = payload[at++] == 1 },
            SysdWire.Kind.GetDesktopShortcut or SysdWire.Kind.GetAppLinks or SysdWire.Kind.StopApp => new SysdRequest(kind, Str()),
            SysdWire.Kind.GetPermissions => new SysdRequest(kind, Str()),
            SysdWire.Kind.SetPermission => new SysdRequest(kind, Str()) { Permission = Str(), Allowed = payload[at++] == 1 },
            SysdWire.Kind.SetAppLinks => new SysdRequest(kind, Str()) { LinkChoice = (LinkChoice)payload[at++] },
            SysdWire.Kind.UninstallPackage => new SysdRequest(kind, Str()) { KeepData = payload[at++] == 1 },
            SysdWire.Kind.ClearPackageData => new SysdRequest(kind, Str()) { CacheOnly = payload[at++] == 1 },
            SysdWire.Kind.ListPackageInfo => new SysdRequest(kind) { Locale = Str() },
            SysdWire.Kind.WaitEvents => new SysdRequest(kind) { Epoch = U64(), After = U64(), TimeoutMs = U32() },
            SysdWire.Kind.WaitDialog => new SysdRequest(kind) { Locale = Str(), TimeoutMs = U32() },
            SysdWire.Kind.DialogShown => new SysdRequest(kind) { DialogId = U64() },
            SysdWire.Kind.FinishDialog => new SysdRequest(kind) { DialogId = U64(), Choice = U16() },
            SysdWire.Kind.RequestDialog => new SysdRequest(kind, Str()) { Dialog = Body(), TimeoutMs = U32() },
            SysdWire.Kind.FinishPicker => new SysdRequest(kind) { DialogId = U64(), Paths = Strs() },
            SysdWire.Kind.GetLocationSettings => new SysdRequest(kind, Str()),
            SysdWire.Kind.SetManualLocation => new SysdRequest(kind, Str()) { Location = Manual() },
            SysdWire.Kind.ReportMissingFunctions => new SysdRequest(kind)
            {
                Entries = Enumerable.Range(0, (int)U32()).Select(_ => new MissingFunction(Str(), U64())).ToList(),
            },
            _ => new SysdRequest(kind),
        };
        if (at != payload.Length)
        {
            throw new SysdProtocolException("trailing bytes");
        }

        return (id, request);
    }

    /// <summary>Writes a length prefix and payload without the client's range checks.</summary>
    public static async Task WriteRawFrameAsync(Stream stream, byte[] payload, CancellationToken ct)
    {
        var prefix = new byte[4];
        BinaryPrimitives.WriteUInt32LittleEndian(prefix, (uint)payload.Length);
        await stream.WriteAsync(prefix.Concat(payload).ToArray(), ct);
        await stream.FlushAsync(ct);
    }
}

/// <summary>Test-only service host.</summary>
internal sealed class FakeHost(bool installed, Func<bool>? start = null) : IServiceHost
{
    public int StartCalls { get; private set; }

    public bool IsInstalled => installed;

    public bool TryStart(out string? error)
    {
        StartCalls++;
        var ok = start?.Invoke() ?? false;
        error = ok ? null : "could not start";
        return ok;
    }
}

/// <summary>Test-only strings: the key itself, with arguments appended.</summary>
internal sealed class KeyStrings : IStrings
{
    public string Get(string key) => key;

    public string Format(string key, params object?[] args) => key + ":" + string.Join("|", args);
}
