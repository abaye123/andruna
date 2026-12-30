using System.Buffers.Binary;
using System.Text;

namespace Andruna.Manager.Core.Sysd;

/// <summary>
/// The sysd pipe protocol, version 1, as defined by crates/andruna-ipc
/// (README.md and src/proto.rs). Every message is one frame:
/// <code>
/// u32 LE  payload length (header + body), 8 ..= 1 MiB
/// u16 LE  protocol version (1)
/// u16 LE  kind
/// u32 LE  request id (a response echoes the id of its request)
/// ...     body
/// </code>
/// Body fields are little-endian integers, one-byte booleans (0 or 1) and
/// strings as a u16 LE byte length followed by UTF-8. Trailing bytes are an
/// error. Decoding never throws anything but <see cref="SysdProtocolException"/>.
/// </summary>
public static class SysdWire
{
    /// <summary>Protocol version this client speaks.</summary>
    public const ushort ProtocolVersion = 1;

    /// <summary>Size of the header that starts every payload.</summary>
    public const int HeaderLength = 8;

    /// <summary>Largest accepted payload (header + body) in bytes.</summary>
    public const int MaxPayloadBytes = 1 << 20;

    /// <summary>Message kinds.</summary>
    public static class Kind
    {
        public const ushort Ping = 0x0001;
        public const ushort Status = 0x0002;
        public const ushort StartPackage = 0x0003;
        public const ushort FocusWindow = 0x0004;
        public const ushort ListPackages = 0x0005;

        // Package manager (0x0006..=0x000B).
        public const ushort InspectPackage = 0x0006;
        public const ushort InstallPackage = 0x0007;
        public const ushort UninstallPackage = 0x0008;
        public const ushort ListPackageInfo = 0x0009;
        public const ushort StartActivity = 0x000A;
        public const ushort ClearPackageData = 0x000B;

        // Events and diagnostics (0x0010..=0x001F).
        public const ushort WaitEvents = 0x0010;
        public const ushort GetMissingFunctions = 0x0011;
        public const ushort ReportMissingFunctions = 0x0012;

        // System dialogs (0x0020..=0x002F).
        public const ushort WaitDialog = 0x0020;
        public const ushort DialogShown = 0x0021;
        public const ushort FinishDialog = 0x0022;
        public const ushort RequestDialog = 0x0023;
        public const ushort FinishPicker = 0x0024;

        // Location settings (0x0040..=0x004F, ADR 0136).
        public const ushort GetLocationSettings = 0x0040;
        public const ushort SetManualLocation = 0x0041;

        // 0x0060..=0x006F: installs with progress and cancel (proto/install.rs).
        public const ushort BeginInstall = 0x0060;
        public const ushort BeginInstallDeletingData = 0x0063;
        public const ushort WaitInstall = 0x0061;
        public const ushort CancelInstall = 0x0062;

        // 0x0070..=0x007F: the installer of record the user set (ADR 0174).
        public const ushort GetInstallerSource = 0x0070;
        public const ushort SetInstallerSource = 0x0071;
        public const ushort GetDesktopShortcut = 0x0072;
        public const ushort SetDesktopShortcut = 0x0073;
        public const ushort GetAppLinks = 0x0090;
        public const ushort SetAppLinks = 0x0091;
        public const ushort GetSiteLinks = 0x0093;
        public const ushort SetSiteLinks = 0x0094;
        public const ushort CheckSiteLinks = 0x0095;
        public const ushort GetAppNetwork = 0x00F0;
        public const ushort SetAppProxy = 0x00F1;
        public const ushort SetAppAdapter = 0x00F2;
        public const ushort GetPermissions = 0x00B0;
        public const ushort SetPermission = 0x00B1;

        // 0x00C0..=0x00CF: the apps that run (ADR 0187).
        public const ushort ListRunningApps = 0x00C0;
        public const ushort StopApp = 0x00C1;

        // 0x00D0..=0x00DF: the saved passwords (ADR 0208).
        public const ushort ListPasswords = 0x00D0;
        public const ushort SetPasswordsEnabled = 0x00D1;
        public const ushort RevealPassword = 0x00D2;
        public const ushort CopyPassword = 0x00D3;
        public const ushort EditPassword = 0x00D4;
        public const ushort DeletePasswords = 0x00D5;
        public const ushort AllowSavingPasswords = 0x00D6;

        // 0x00E0..=0x00EF: the accounts of the user's apps (ADR 0245).
        public const ushort ListAccounts = 0x00E0;
        public const ushort RemoveAccount = 0x00E1;
        public const ushort HideAccount = 0x00E2;

        // 0x0100..=0x010F: saving and restoring an app's data (ADR 0263).
        public const ushort CheckBackup = 0x0100;
        public const ushort SaveAppData = 0x0101;
        public const ushort RestoreAppData = 0x0102;
        public const ushort WaitBackup = 0x0103;
        public const ushort CancelBackup = 0x0104;

        // 0x0080..=0x008F: the Google account and the Google services tier (ADR 0181).
        public const ushort GetGoogleAccount = 0x0080;
        public const ushort BeginGoogleSignIn = 0x0081;
        public const ushort CancelGoogleSignIn = 0x0082;
        public const ushort GoogleSignOut = 0x0083;
        public const ushort WaitGoogleAccount = 0x0084;
        public const ushort SetGoogleTier = 0x0085;

        public const ushort Pong = 0x8001;
        public const ushort StatusReply = 0x8002;
        public const ushort Started = 0x8003;
        public const ushort Focused = 0x8004;
        public const ushort Packages = 0x8005;
        public const ushort PackageDetails = 0x8006;
        public const ushort Installed = 0x8007;
        public const ushort Uninstalled = 0x8008;
        public const ushort PackageInfos = 0x8009;
        public const ushort DataCleared = 0x800B;
        public const ushort Events = 0x8010;
        public const ushort MissingFunctions = 0x8011;
        public const ushort Reported = 0x8012;
        public const ushort Dialogs = 0x8020;
        public const ushort DialogShownNoted = 0x8021;
        public const ushort DialogFinished = 0x8022;
        public const ushort DialogResult = 0x8023;
        public const ushort PickResult = 0x8024;
        public const ushort LocationSettings = 0x8040;
        public const ushort ManualLocationSet = 0x8041;
        public const ushort InstallBegun = 0x8060;
        public const ushort InstallProgress = 0x8061;
        public const ushort InstallCancelNoted = 0x8062;
        public const ushort InstallerSource = 0x8070;
        public const ushort DesktopShortcut = 0x8072;
        public const ushort AppLinks = 0x8090;
        public const ushort SiteLinks = 0x8093;
        public const ushort AppNetwork = 0x80F0;
        public const ushort Permissions = 0x80B0;
        public const ushort RunningApps = 0x80C0;
        public const ushort GoogleAccount = 0x8080;
        public const ushort Passwords = 0x80D0;
        public const ushort PasswordsChanged = 0x80D1;
        public const ushort PasswordRevealed = 0x80D2;
        public const ushort PasswordNotVerified = 0x80D3;
        public const ushort Accounts = 0x80E0;
        public const ushort AccountsChanged = 0x80E1;
        public const ushort BackupPossible = 0x8100;
        public const ushort BackupBegun = 0x8101;
        public const ushort BackupProgress = 0x8102;
        public const ushort AppDataSaved = 0x8103;
        public const ushort AppDataRestored = 0x8104;
        public const ushort BackupCancelNoted = 0x8105;
        public const ushort Error = 0x80FF;
    }

    /// <summary>Event types inside an Events response.</summary>
    public static class EventType
    {
        public const ushort NotificationPosted = 1;
        public const ushort NotificationRemoved = 2;
        public const ushort AppCrashed = 3;
        public const ushort MicrophoneInUse = 4;
        public const ushort MicrophoneBlocked = 5;
    }

    /// <summary>Dialog types inside a dialog.</summary>
    public static class DialogType
    {
        public const ushort Permission = 1;
        public const ushort Crash = 2;
        public const ushort FilePicker = 3;
        public const ushort CameraSource = 4;
        public const ushort Chooser = 5;
        public const ushort SignInOffer = 6;
        public const ushort Accounts = 11;
        public const ushort TakePicture = 12;
        public const ushort AccountAccess = 13;
        public const ushort FrameImage = 14;
        public const ushort MediaRequest = 15;

        public const ushort WifiJoin = 17;
        public const ushort SavePassword = 7;
        public const ushort Install = 8;
        public const ushort Uninstall = 9;
        public const ushort InstallFailed = 10;
        public const ushort InstallSet = 16;
    }

    /// <summary>Encodes a request payload (without the length prefix).</summary>
    public static byte[] EncodeRequest(SysdRequest request, uint id)
    {
        var w = new Writer(request.Kind, id);
        switch (request.Kind)
        {
            case Kind.StartPackage or Kind.FocusWindow or Kind.GetMissingFunctions:
                w.Str(request.Package ?? string.Empty);
                break;
            case Kind.StartActivity:
                w.Str(request.Package ?? string.Empty);
                w.Str(request.Activity ?? string.Empty);
                break;
            case Kind.InspectPackage:
                w.Strs(request.Paths ?? []);
                w.Str(request.Locale ?? string.Empty);
                break;
            case Kind.InstallPackage or Kind.BeginInstall:
                w.Strs(request.Paths ?? []);
                break;
            case Kind.BeginInstallDeletingData:
                w.Strs(request.Paths ?? []);
                w.U64(request.DataVersionCode);
                break;
            case Kind.WaitInstall:
                w.U64(request.InstallId);
                w.U32(request.Sequence);
                w.U32(request.TimeoutMs);
                break;
            case Kind.CancelInstall:
                w.U64(request.InstallId);
                break;
            case Kind.CheckBackup:
                w.Str(request.Package ?? string.Empty);
                break;
            case Kind.SaveAppData or Kind.RestoreAppData:
                var backup = request.Backup ?? new BackupArguments();
                w.Str(request.Package ?? string.Empty);
                w.Str(backup.Path);
                w.Secret(backup.Password);
                return w.TakeSecret();
            case Kind.WaitBackup:
                w.U64(request.BackupJob);
                w.U32(request.Sequence);
                w.U32(request.TimeoutMs);
                break;
            case Kind.CancelBackup:
                w.U64(request.BackupJob);
                break;
            case Kind.WaitGoogleAccount:
                w.U32(request.Sequence);
                w.U32(request.TimeoutMs);
                break;
            case Kind.SetGoogleTier:
                w.U8((byte)request.Tier);
                break;
            case Kind.ListPasswords or Kind.ListAccounts:
                w.Str(request.Locale ?? string.Empty);
                break;
            case >= Kind.SetPasswordsEnabled and <= Kind.AllowSavingPasswords:
                w.Passwords(request.Kind, request.Passwords ?? new PasswordArguments());
                break;
            case Kind.RemoveAccount or Kind.HideAccount:
                w.Str(request.Account?.Name ?? string.Empty);
                w.Str(request.Account?.Type ?? string.Empty);
                if (request.Kind == Kind.HideAccount)
                {
                    w.Str(request.Package ?? string.Empty);
                }

                break;
            case Kind.GetInstallerSource:
                w.Str(request.Package ?? string.Empty);
                break;
            case Kind.SetInstallerSource:
                w.Str(request.Package ?? string.Empty);
                w.U8((byte)request.InstallerChoice);
                break;
            case Kind.SetDesktopShortcut:
            case Kind.SetSiteLinks:
                w.Str(request.Package ?? string.Empty);
                w.U8(request.Allowed ? (byte)1 : (byte)0);
                break;
            case Kind.SetAppProxy:
                var proxy = request.Proxy ?? new AppProxy(ProxyMode.Windows, string.Empty, 0, string.Empty, null);
                w.Str(request.Package ?? string.Empty);
                w.U8((byte)proxy.Mode);
                w.Str(proxy.Host);
                w.U16(proxy.Port);
                w.Str(proxy.User);
                w.U8(proxy.Password is null ? (byte)0 : (byte)1);
                if (proxy.Password is not null)
                {
                    w.Str(proxy.Password);
                }

                w.U8((byte)proxy.Kind);
                w.U8(proxy.All ? (byte)1 : (byte)0);
                break;
            case Kind.SetAppAdapter:
                w.Str(request.Package ?? string.Empty);
                w.Str(request.Adapter ?? string.Empty);
                w.U8(request.Allowed ? (byte)1 : (byte)0);
                break;
            case Kind.GetDesktopShortcut:
            case Kind.GetAppNetwork:
            case Kind.GetAppLinks:
            case Kind.GetSiteLinks:
            case Kind.CheckSiteLinks:
            case Kind.StopApp:
                w.Str(request.Package ?? string.Empty);
                break;
            case Kind.GetPermissions:
                w.Str(request.Package ?? string.Empty);
                break;
            case Kind.SetPermission:
                w.Str(request.Package ?? string.Empty);
                w.Str(request.Permission ?? string.Empty);
                w.U8(request.Allowed ? (byte)1 : (byte)0);
                break;
            case Kind.SetAppLinks:
                w.Str(request.Package ?? string.Empty);
                w.U8((byte)request.LinkChoice);
                break;
            case Kind.UninstallPackage:
                w.Str(request.Package ?? string.Empty);
                w.U8(request.KeepData ? (byte)1 : (byte)0);
                break;
            case Kind.ClearPackageData:
                w.Str(request.Package ?? string.Empty);
                w.U8(request.CacheOnly ? (byte)1 : (byte)0);
                break;
            case Kind.ListPackageInfo:
                w.Str(request.Locale ?? string.Empty);
                break;
            case Kind.WaitEvents:
                w.U64(request.Epoch);
                w.U64(request.After);
                w.U32(request.TimeoutMs);
                break;
            case Kind.WaitDialog:
                w.Str(request.Locale ?? string.Empty);
                w.U32(request.TimeoutMs);
                break;
            case Kind.DialogShown:
                w.U64(request.DialogId);
                break;
            case Kind.FinishDialog:
                w.U64(request.DialogId);
                w.U16(request.Choice);
                break;
            case Kind.RequestDialog:
                w.Str(request.Package ?? string.Empty);
                w.Body(request.Dialog ?? new DialogBody.Unknown(0));
                w.U32(request.TimeoutMs);
                break;
            case Kind.FinishPicker:
                w.U64(request.DialogId);
                w.Strs(request.Paths ?? []);
                break;
            case Kind.GetLocationSettings:
                w.Str(request.Package ?? string.Empty);
                break;
            case Kind.SetManualLocation:
                w.Str(request.Package ?? string.Empty);
                w.Manual(request.Location);
                break;
            case Kind.ReportMissingFunctions:
                var entries = request.Entries ?? [];
                w.U32((uint)entries.Count);
                foreach (var e in entries)
                {
                    w.Str(e.Name);
                    w.U64(e.Calls);
                }

                break;
        }

        return w.ToArray();
    }

    /// <summary>Decodes a response payload and returns the request id it answers.</summary>
    public static (uint Id, SysdResponse Response) DecodeResponse(ReadOnlySpan<byte> payload)
    {
        var r = new Reader(payload);
        var version = r.U16();
        var kind = r.U16();
        var id = r.U32();
        if (version != ProtocolVersion)
        {
            throw new SysdProtocolException($"unsupported protocol version {version}");
        }

        SysdResponse response = kind switch
        {
            Kind.Pong => new SysdResponse.Pong(r.U16()),
            Kind.StatusReply => new SysdResponse.StatusReply(new SysdStatus(
                Pid: r.U32(),
                UptimeMs: r.U64(),
                Connections: r.U32(),
                Hosts: r.U32(),
                IdleTimeoutMs: r.U64(),
                Version: r.Str())),
            Kind.Started => new SysdResponse.Started(r.U32(), r.Bool()),
            Kind.Focused => new SysdResponse.Focused(),
            Kind.Packages => new SysdResponse.Packages(r.StrList()),
            Kind.PackageDetails => new SysdResponse.Details(new PackageDetails(
                Package: r.Str(),
                VersionCode: r.U64(),
                VersionName: r.Str(),
                Label: r.Str(),
                MinSdk: r.U32(),
                TargetSdk: r.U32(),
                SignerSha256: r.Str(),
                SignatureScheme: r.U8(),
                Permissions: r.StrList(),
                NativeAbis: r.StrList(),
                SelectedAbi: r.Str(),
                InstalledVersionCode: r.U64(),
                IconPngPath: r.Str(),
                LinkSchemes: r.StrList(),
                NewerDataVersionCode: r.U64(),
                NewerDataVersionName: r.Str())),
            Kind.Installed => new SysdResponse.Installed(new InstallOutcome(
                Package: r.Str(),
                VersionCode: r.U64(),
                VersionName: r.Str(),
                Updated: r.Bool(),
                Compile: (CompileStatus)r.U8(),
                CompileMessage: r.Str(),
                Shortcuts: r.U32())),
            Kind.Uninstalled => new SysdResponse.Uninstalled(),
            Kind.DataCleared => new SysdResponse.DataCleared(r.U64()),
            Kind.PackageInfos => new SysdResponse.PackageInfos(r.PackageInfos()),
            Kind.Events => new SysdResponse.Events(r.EventBatch()),
            Kind.MissingFunctions => new SysdResponse.MissingFunctions(new MissingFunctionReport(r.U64(), r.MissingFunctions())),
            Kind.Reported => new SysdResponse.Reported(),
            Kind.Dialogs => new SysdResponse.Dialogs(r.DialogBatch()),
            Kind.DialogShownNoted => new SysdResponse.DialogShownNoted(),
            Kind.DialogFinished => new SysdResponse.DialogFinished(),
            Kind.DialogResult => new SysdResponse.DialogResult(new DialogOutcome(r.U16(), r.U64())),
            Kind.PickResult => new SysdResponse.PickResult(r.PickOutcome()),
            Kind.LocationSettings => new SysdResponse.Location(new LocationSettings((WindowsLocation)r.U8(), r.Bool(), r.Manual(), r.Manual(), r.AtEnd ? LocationUses.None : (LocationUses)r.U8())),
            Kind.ManualLocationSet => new SysdResponse.ManualLocationSet(),
            Kind.InstallBegun => new SysdResponse.InstallBegun(r.U64()),
            Kind.InstallProgress => new SysdResponse.Progress(new InstallProgress(
                Sequence: r.U32(),
                Stage: (InstallProgressStage)r.U8(),
                Done: r.U64(),
                Total: r.U64(),
                Cancellable: r.Bool())),
            Kind.InstallCancelNoted => new SysdResponse.InstallCancelNoted(r.Bool()),
            Kind.InstallerSource => new SysdResponse.InstallerSource(new InstallerSourceInfo(
                (InstallerChoice)r.U8(), r.Bool(), r.U64(), r.Str())),
            Kind.DesktopShortcut => new SysdResponse.DesktopShortcut(new DesktopShortcutInfo(r.Bool(), r.Bool())),
            Kind.AppNetwork => new SysdResponse.AppNetwork(new AppNetworkInfo(
                (ProxyMode)r.U8(), r.Str(), r.U16(), r.Str(), r.Bool(), r.Str(), r.Str(), r.Bool(), r.Bool(), r.Adapters(),
                r.ProxyKind(out var all), all)),
            Kind.SiteLinks => new SysdResponse.SiteLinks(new SiteLinksInfo(r.Bool(), r.Bool(), r.SiteLinks())),
            Kind.AppLinks => new SysdResponse.AppLinks(new AppLinksInfo((LinkChoice)r.U8(), r.AppLinks())),
            Kind.Permissions => new SysdResponse.Permissions(r.Permissions()),
            Kind.RunningApps => new SysdResponse.RunningApps(r.RunningApps()),
            Kind.GoogleAccount => new SysdResponse.GoogleAccount(r.GoogleAccount()),
            Kind.Passwords => new SysdResponse.Passwords(r.Passwords()),
            Kind.PasswordsChanged => new SysdResponse.PasswordsChanged(),
            Kind.PasswordRevealed => new SysdResponse.PasswordRevealed(r.Text()),
            Kind.Accounts => new SysdResponse.Accounts(r.Accounts()),
            Kind.AccountsChanged => new SysdResponse.AccountsChanged(),
            Kind.PasswordNotVerified => new SysdResponse.PasswordNotVerified(r.U8()),
            Kind.BackupPossible => new SysdResponse.BackupPossible(),
            Kind.BackupBegun => new SysdResponse.BackupBegun(r.U64()),
            Kind.BackupProgress => new SysdResponse.BackupProgressed(new BackupProgress(
                Sequence: r.U32(),
                Stage: (BackupStage)r.U8(),
                Done: r.U64(),
                Total: r.U64(),
                Cancellable: r.Bool())),
            Kind.AppDataSaved => new SysdResponse.AppDataSaved(r.U64(), r.U64(), r.U64(), r.U64()),
            Kind.AppDataRestored => new SysdResponse.AppDataRestored(r.U64(), r.U64(), (BackupKeys)r.U8(), r.U32()),
            Kind.BackupCancelNoted => new SysdResponse.BackupCancelNoted(r.Bool()),
            Kind.Error => new SysdResponse.Error(SysdErrorCodes.FromWire(r.U16()), r.Str()),
            _ => throw new SysdProtocolException($"unknown message kind 0x{kind:x4}"),
        };
        r.End();
        return (id, response);
    }

    /// <summary>Writes one frame (length prefix and payload) in a single write.</summary>
    public static async Task WriteFrameAsync(Stream stream, byte[] payload, CancellationToken ct)
    {
        if (payload.Length < HeaderLength || payload.Length > MaxPayloadBytes)
        {
            throw new SysdProtocolException($"frame length {payload.Length} is out of range");
        }

        var frame = new byte[4 + payload.Length];
        BinaryPrimitives.WriteUInt32LittleEndian(frame, (uint)payload.Length);
        payload.CopyTo(frame, 4);
        try
        {
            await stream.WriteAsync(frame, ct).ConfigureAwait(false);
            await stream.FlushAsync(ct).ConfigureAwait(false);
        }
        finally
        {
            // Some requests have a password.
            System.Security.Cryptography.CryptographicOperations.ZeroMemory(frame);
        }
    }

    /// <summary>
    /// Reads one frame and returns its payload. The length is checked before
    /// the payload is read, so an out-of-range length never allocates.
    /// </summary>
    public static async Task<byte[]> ReadFrameAsync(Stream stream, CancellationToken ct)
    {
        var prefix = new byte[4];
        await ReadExactlyAsync(stream, prefix, isPrefix: true, ct).ConfigureAwait(false);
        var length = BinaryPrimitives.ReadUInt32LittleEndian(prefix);
        if (length < HeaderLength || length > MaxPayloadBytes)
        {
            throw new SysdProtocolException($"frame length {length} is out of range");
        }

        var payload = new byte[length];
        await ReadExactlyAsync(stream, payload, isPrefix: false, ct).ConfigureAwait(false);
        return payload;
    }

    private static async Task ReadExactlyAsync(Stream stream, byte[] buffer, bool isPrefix, CancellationToken ct)
    {
        var offset = 0;
        while (offset < buffer.Length)
        {
            var read = await stream.ReadAsync(buffer.AsMemory(offset), ct).ConfigureAwait(false);
            if (read == 0)
            {
                throw new SysdConnectionClosedException(isPrefix && offset == 0);
            }

            offset += read;
        }
    }

    private sealed class Writer
    {
        private readonly List<byte> _bytes = new(64);

        public Writer(ushort kind, uint id)
        {
            U16(ProtocolVersion);
            U16(kind);
            U32(id);
        }

        private Writer()
        {
        }

        /// <summary>A dialog body: type, length, then the fields of that type.</summary>
        public void Body(DialogBody dialog)
        {
            var b = new Writer();
            ushort type;
            switch (dialog)
            {
                case DialogBody.Permission p:
                    type = DialogType.Permission;
                    b.Str(p.Group);
                    b.Strs(p.Permissions);
                    b.U8(p.OneTime ? (byte)1 : (byte)0);
                    b.U8((byte)p.WindowsLocation);
                    break;
                case DialogBody.Crash c:
                    type = DialogType.Crash;
                    b.U32(c.Pid);
                    b.U32(c.ExitCode);
                    b.Str(c.Reason);
                    if (c.Closed || c.NotOpened || c.Details.Length > 0)
                    {
                        b.U8(c.Closed ? (byte)1 : (byte)0);
                    }

                    if (c.NotOpened || c.Details.Length > 0)
                    {
                        b.Str(c.Details);
                    }

                    if (c.NotOpened)
                    {
                        b.U8(1);
                    }

                    break;
                case DialogBody.FilePicker f:
                    type = DialogType.FilePicker;
                    b.U8((byte)f.Mode);
                    b.Strs(f.MimeTypes);
                    b.Strs(f.Patterns);
                    b.U8(f.Multiple ? (byte)1 : (byte)0);
                    b.Str(f.SuggestedName);
                    b.Str(f.InitialDir);
                    break;
                case DialogBody.CameraSource cs:
                    type = DialogType.CameraSource;
                    b.Str(cs.Camera);
                    break;
                case DialogBody.Chooser c:
                    type = DialogType.Chooser;
                    b.Str(c.Title);
                    b.U8(c.OfferAlways ? (byte)1 : (byte)0);
                    b.U32((uint)c.Targets.Count);
                    foreach (var t in c.Targets)
                    {
                        b.Str(t.Package);
                        b.Str(t.Activity);
                        b.Str(t.Label);
                        b.Str(t.Detail);
                        b.Str(t.IconPngPath);
                    }

                    break;
                case DialogBody.Accounts a:
                    type = DialogType.Accounts;
                    b.Strs(a.Names);
                    b.Strs(a.Apps);
                    break;
                case DialogBody.AccountAccess a:
                    type = DialogType.AccountAccess;
                    b.Str(a.Account);
                    b.Str(a.App);
                    break;
                case DialogBody.MediaRequest m:
                    type = DialogType.MediaRequest;
                    b.U8((byte)m.Action);
                    b.U32(m.Count);
                    b.Strs(m.Names);
                    break;
                case DialogBody.WifiJoin j:
                    type = DialogType.WifiJoin;
                    b.U32((uint)j.Networks.Count);
                    foreach (var n in j.Networks)
                    {
                        b.Str(n.Name);
                        b.U8(n.Secured ? (byte)1 : (byte)0);
                        b.U8(n.Bars);
                    }

                    b.U8(j.Leaves ? (byte)1 : (byte)0);
                    break;
                case DialogBody.TakePicture t:
                    type = DialogType.TakePicture;
                    b.Str(t.Folder);
                    b.U8(t.Image ? (byte)1 : (byte)0);
                    break;
                case DialogBody.FrameImage f:
                    type = DialogType.FrameImage;
                    b.Str(f.Path);
                    b.U32(f.Width);
                    b.U32(f.Height);
                    break;
                case DialogBody.SignInOffer o:
                    type = DialogType.SignInOffer;
                    b.U32(unchecked((uint)o.Left));
                    b.U32(unchecked((uint)o.Top));
                    b.U32(o.Width);
                    b.U32(o.Height);
                    b.U8(o.RightToLeft ? (byte)1 : (byte)0);
                    b.Strs(o.Users);
                    break;
                case DialogBody.SavePassword s:
                    type = DialogType.SavePassword;
                    b.Str(s.User);
                    b.U8(s.Update ? (byte)1 : (byte)0);
                    break;
                case DialogBody.Install i:
                    type = DialogType.Install;
                    b.Install(i);
                    break;
                case DialogBody.InstallSet set:
                    type = DialogType.InstallSet;
                    b.U32((uint)set.Apps.Count);
                    foreach (var app in set.Apps)
                    {
                        b.Install(app);
                    }

                    break;
                case DialogBody.Uninstall un:
                    type = DialogType.Uninstall;
                    b.Str(un.Package);
                    b.Str(un.Label);
                    b.Str(un.IconPngPath);
                    break;
                case DialogBody.InstallFailed f:
                    type = DialogType.InstallFailed;
                    b.Str(f.Package);
                    b.Str(f.Label);
                    b.Str(f.IconPngPath);
                    b.U32(unchecked((uint)f.Status));
                    break;
                case DialogBody.Unknown u:
                    type = u.Type;
                    break;
                default:
                    throw new ArgumentException("unknown dialog body", nameof(dialog));
            }

            U16(type);
            U32((uint)b._bytes.Count);
            _bytes.AddRange(b._bytes);
        }

        private void Install(DialogBody.Install i)
        {
            Str(i.Package);
            Str(i.Label);
            Str(i.IconPngPath);
            Str(i.VersionName);
            U64(i.VersionCode);
            Str(i.InstalledVersionName);
            U64(i.InstalledVersionCode);
            Strs(i.Permissions);
            Strs(i.NewPermissions);
            U64(i.NewerDataVersionCode);
            Str(i.NewerDataVersionName);
        }

        public byte[] ToArray() => [.. _bytes];

        /// <summary>A saved password request after the list (proto/passwords.rs).</summary>
        public void Passwords(ushort kind, PasswordArguments p)
        {
            switch (kind)
            {
                case Kind.SetPasswordsEnabled:
                    U8(p.Enabled ? (byte)1 : (byte)0);
                    break;
                case Kind.RevealPassword or Kind.CopyPassword:
                    U64(p.Ids[0]);
                    U64(p.Window);
                    break;
                case Kind.EditPassword:
                    U64(p.Ids[0]);
                    Bytes(Encoding.UTF8.GetBytes(p.User));
                    U8(p.Password is null ? (byte)0 : (byte)1);
                    if (p.Password is not null)
                    {
                        Bytes(Encoding.UTF8.GetBytes(p.Password));
                    }

                    break;
                case Kind.DeletePasswords:
                    U32((uint)p.Ids.Count);
                    foreach (var id in p.Ids)
                    {
                        U64(id);
                    }

                    break;
                default:
                    U64(p.Ids[0]);
                    break;
            }
        }

        /// <summary>
        /// Bytes that must not stay in memory: the buffer grows before they are
        /// in it, so <see cref="TakeSecret"/> can clear the only copy.
        /// </summary>
        public void Secret(byte[] value)
        {
            _bytes.EnsureCapacity(_bytes.Count + sizeof(uint) + value.Length);
            Bytes(value);
        }

        /// <summary>The payload, whose copy here is cleared.</summary>
        public byte[] TakeSecret()
        {
            var payload = _bytes.ToArray();
            System.Security.Cryptography.CryptographicOperations.ZeroMemory(
                System.Runtime.InteropServices.CollectionsMarshal.AsSpan(_bytes));
            return payload;
        }

        private void Bytes(byte[] value)
        {
            U32((uint)value.Length);
            _bytes.AddRange(value);
        }

        /// <summary>An optional manual location: a flag, then latitude, longitude, accuracy and label.</summary>
        public void Manual(ManualLocation? l)
        {
            if (l is null)
            {
                U8(0);
                return;
            }

            U8(1);
            U32(unchecked((uint)l.LatitudeE7));
            U32(unchecked((uint)l.LongitudeE7));
            U32(l.AccuracyM);
            Str(l.Label);
        }

        public void Strs(IReadOnlyList<string> values)
        {
            U32((uint)values.Count);
            foreach (var v in values)
            {
                Str(v);
            }
        }

        public void U8(byte v) => _bytes.Add(v);

        public void U64(ulong v)
        {
            for (var i = 0; i < 8; i++)
            {
                _bytes.Add((byte)(v >> (8 * i)));
            }
        }

        public void Str(string value)
        {
            var bytes = Encoding.UTF8.GetBytes(value);
            if (bytes.Length > ushort.MaxValue)
            {
                throw new ArgumentException("string is longer than 65535 UTF-8 bytes", nameof(value));
            }

            U16((ushort)bytes.Length);
            _bytes.AddRange(bytes);
        }

        public void U16(ushort v)
        {
            _bytes.Add((byte)v);
            _bytes.Add((byte)(v >> 8));
        }

        public void U32(uint v)
        {
            for (var i = 0; i < 4; i++)
            {
                _bytes.Add((byte)(v >> (8 * i)));
            }
        }
    }

    /// <summary>A notification's progress of unknown length; 0xFFFF is none, others are thousandths.</summary>
    private const ushort ProgressBusy = 0xFFFE;

    /// <summary>
    /// A NotificationPosted body: six fields, then importance, activity and
    /// icon, then what ADR 0200 added, then the buttons (ADR 0207), when
    /// the encoder wrote them.
    /// </summary>
    private static SysdEvent.NotificationPosted ReadNotification(ref Reader body, ulong seq, ulong time)
    {
        var n = new SysdEvent.NotificationPosted(seq, time, body.Str(), body.I32(), body.Str(), body.Str(), body.Str(), body.Str());
        if (body.AtEnd)
        {
            return n;
        }

        var importance = body.U8();
        var activity = body.Str();
        var icon = body.Bytes();
        n = n with { Importance = importance, Activity = activity, Icon = icon.Length > 0 ? new PngImage(icon) : null };
        if (body.AtEnd)
        {
            return n;
        }

        var subText = body.Str();
        var picture = body.Bytes();
        var progress = body.U16();
        n = n with
        {
            SubText = subText,
            Picture = picture.Length > 0 ? new PictureImage(picture) : null,
            Progress = progress switch
            {
                ProgressBusy => new NotificationProgress(null),
                <= 1000 => new NotificationProgress(progress / 1000.0),
                _ => null,
            },
            AlertOnce = body.U8() != 0,
        };
        if (body.AtEnd)
        {
            return n;
        }

        var actions = new NotificationAction[body.U8()];
        for (var i = 0; i < actions.Length; i++)
        {
            var (index, key, title) = (body.U8(), body.U32(), body.Str());
            var (typed, label) = (body.Bool(), body.Str());
            actions[i] = new NotificationAction(index, key, title, typed ? label : null);
        }

        return n with { Actions = new(actions) };
    }

    private ref struct Reader(ReadOnlySpan<byte> bytes)
    {
        private static readonly UTF8Encoding StrictUtf8 = new(encoderShouldEmitUTF8Identifier: false, throwOnInvalidBytes: true);

        private ReadOnlySpan<byte> _rest = bytes;

        public byte U8() => Take(1)[0];

        public ushort U16() => BinaryPrimitives.ReadUInt16LittleEndian(Take(2));

        public int I32() => BinaryPrimitives.ReadInt32LittleEndian(Take(4));

        public uint U32() => BinaryPrimitives.ReadUInt32LittleEndian(Take(4));

        public ulong U64() => BinaryPrimitives.ReadUInt64LittleEndian(Take(8));

        public bool Bool()
        {
            var b = Take(1)[0];
            return b switch
            {
                0 => false,
                1 => true,
                _ => throw new SysdProtocolException($"invalid boolean {b}"),
            };
        }

        public string Str()
        {
            var bytes = Take(U16());
            try
            {
                return StrictUtf8.GetString(bytes);
            }
            catch (DecoderFallbackException)
            {
                throw new SysdProtocolException("string is not UTF-8");
            }
        }

        public IReadOnlyList<RunningApp> RunningApps()
        {
            // A package's length prefix and its state: at least 3 bytes.
            var n = Count(3);
            var list = new List<RunningApp>(n);
            for (var i = 0; i < n; i++)
            {
                list.Add(new RunningApp(Str(), (RunState)U8()));
            }

            return list;
        }

        public IReadOnlyList<PermissionSetting> Permissions()
        {
            // A name's length prefix and its state: at least 3 bytes.
            var n = Count(3);
            var list = new List<PermissionSetting>(n);
            for (var i = 0; i < n; i++)
            {
                list.Add(new PermissionSetting(Str(), (PermissionState)U8()));
            }

            return list;
        }

        public IReadOnlyList<AdapterInfo> Adapters()
        {
            // The length prefixes of the id and the name.
            var n = Count(4);
            var list = new List<AdapterInfo>(n);
            for (var i = 0; i < n; i++)
            {
                list.Add(new AdapterInfo(Str(), Str()));
            }

            return list;
        }

        /// <summary>What the app's proxy speaks and whether it takes all connections; an older sysd says neither.</summary>
        public ProxyKind ProxyKind(out bool all)
        {
            if (AtEnd)
            {
                all = false;
                return Sysd.ProxyKind.Http;
            }

            var kind = (ProxyKind)U8();
            all = Bool();
            return kind;
        }

        public IReadOnlyList<SiteLink> SiteLinks()
        {
            // A host's length prefix and its state: at least 3 bytes.
            var n = Count(3);
            var list = new List<SiteLink>(n);
            for (var i = 0; i < n; i++)
            {
                list.Add(new SiteLink(Str(), (SiteState)U8()));
            }

            return list;
        }

        public IReadOnlyList<AppLink> AppLinks()
        {
            // A scheme's length prefix and its state: at least 3 bytes.
            var n = Count(3);
            var list = new List<AppLink>(n);
            for (var i = 0; i < n; i++)
            {
                list.Add(new AppLink(Str(), (LinkState)U8()));
            }

            return list;
        }

        public IReadOnlyList<string> StrList()
        {
            var count = U32();

            // Each entry needs at least its two length bytes, so a larger
            // count is rejected before allocating.
            if (count > (uint)(_rest.Length / 2))
            {
                throw new SysdProtocolException("message is truncated");
            }

            var list = new List<string>((int)count);
            for (var i = 0; i < count; i++)
            {
                list.Add(Str());
            }

            return list;
        }

        /// <summary>A u32 count of entries of at least <paramref name="min"/> bytes, checked before allocating.</summary>
        public int Count(int min)
        {
            var count = U32();
            if (count > (uint)(_rest.Length / min))
            {
                throw new SysdProtocolException("message is truncated");
            }

            return (int)count;
        }

        public IReadOnlyList<PackageInfo> PackageInfos()
        {
            var n = Count((7 * 2) + (3 * 8) + 4);
            var list = new List<PackageInfo>(n);
            for (var i = 0; i < n; i++)
            {
                list.Add(new PackageInfo(
                    Package: Str(),
                    Label: Str(),
                    VersionCode: U64(),
                    VersionName: Str(),
                    IconIcoPath: Str(),
                    IconPngPath: Str(),
                    LauncherActivities: StrList(),
                    InstalledMs: U64(),
                    SizeBytes: U64(),
                    AppUserModelId: Str()));
            }

            return list;
        }

        public IReadOnlyList<MissingFunction> MissingFunctions()
        {
            var n = Count(10);
            var list = new List<MissingFunction>(n);
            for (var i = 0; i < n; i++)
            {
                list.Add(new MissingFunction(Str(), U64()));
            }

            return list;
        }

        public SysdEventBatch EventBatch()
        {
            var epoch = U64();
            var next = U64();
            var missed = Bool();
            var n = Count(22);
            var events = new List<SysdEvent>(n);
            for (var i = 0; i < n; i++)
            {
                var seq = U64();
                var time = U64();
                var type = U16();
                var body = new Reader(Take((int)Math.Min(U32(), (uint)int.MaxValue)));
                SysdEvent e = type switch
                {
                    EventType.NotificationPosted => ReadNotification(ref body, seq, time),
                    EventType.NotificationRemoved => new SysdEvent.NotificationRemoved(seq, time, body.Str(), body.I32(), body.Str()),
                    EventType.AppCrashed => new SysdEvent.AppCrashed(seq, time, body.Str(), body.U32(), body.U32(), body.Str()),
                    EventType.MicrophoneInUse => new SysdEvent.MicrophoneInUse(seq, time, body.Str(), body.Bool()),
                    EventType.MicrophoneBlocked => new SysdEvent.MicrophoneBlocked(seq, time, body.Str()),
                    _ => new SysdEvent.Unknown(seq, time, type),
                };
                if (e is not SysdEvent.Unknown)
                {
                    body.End();
                }

                events.Add(e);
            }

            return new SysdEventBatch(epoch, next, missed, events);
        }

        public DialogBatch DialogBatch()
        {
            var n = Count(8);
            var cancelled = new List<ulong>(n);
            for (var i = 0; i < n; i++)
            {
                cancelled.Add(U64());
            }

            SysdDialog? dialog = null;
            if (Bool())
            {
                var id = U64();
                var package = Str();
                var label = Str();
                var icon = Str();
                dialog = new SysdDialog(id, package, label, icon, DialogBodyOf());
            }

            return new DialogBatch(cancelled, dialog);
        }

        /// <summary>The accounts (0x80E0).</summary>
        public IReadOnlyList<AccountEntry> Accounts()
        {
            // An entry: five length prefixes and a count.
            var entries = new List<AccountEntry>();
            for (var n = Count((5 * 2) + 4); n > 0; n--)
            {
                var account = new UserAccount(Str(), Str());
                var app = AccountApp();
                var seenBy = new List<AccountApp>();
                for (var k = Count(3 * 2); k > 0; k--)
                {
                    seenBy.Add(AccountApp());
                }

                entries.Add(new AccountEntry(account, app, seenBy));
            }

            return entries;
        }

        private AccountApp AccountApp() => new(Str(), Str(), Str());

        /// <summary>The Passwords body (0x80D0).</summary>
        public PasswordList Passwords()
        {
            var enabled = Bool();
            var hello = U8();

            // An owner: its id, three length prefixes and its state.
            var entries = new List<SavedSignIn>();
            for (var n = Count(8 + (3 * 2) + 1 + 4 + 8); n > 0; n--)
            {
                entries.Add(new SavedSignIn(PasswordOwner(), Text(), U64()));
            }

            var never = new List<PasswordOwner>();
            for (var n = Count(8 + (3 * 2) + 1); n > 0; n--)
            {
                never.Add(PasswordOwner());
            }

            return new PasswordList(enabled, hello, entries, never);
        }

        private PasswordOwner PasswordOwner()
        {
            var owner = new PasswordOwner(U64(), Str(), Str(), Str(), (PasswordApp)U8());
            return Enum.IsDefined(owner.App) ? owner : throw new SysdProtocolException("unknown app state");
        }

        /// <summary>UTF-8 text with a u32 length: a user name or a password.</summary>
        public string Text()
        {
            try
            {
                return StrictUtf8.GetString(Bytes());
            }
            catch (DecoderFallbackException)
            {
                throw new SysdProtocolException("text is not UTF-8");
            }
        }

        /// <summary>The GoogleAccount body (0x8080); an empty picture is none.</summary>
        public GoogleAccountState GoogleAccount()
        {
            var seq = U32();
            var tier = (GoogleTier)U8();
            var signIn = (GoogleSignInState)U8();
            var outcome = (GoogleSignInOutcome)U8();
            var email = Str();
            var avatar = Bytes();
            return new GoogleAccountState(seq, tier, signIn, outcome, email, avatar.Length > 0 ? new PngImage(avatar) : null, Str());
        }

        public ManualLocation? Manual() => Bool() ? new ManualLocation(I32(), I32(), U32(), Str()) : null;

        public PickOutcome PickOutcome()
        {
            var shown = U64();
            var n = Count(14);
            var docs = new List<PickedDocument>(n);
            for (var i = 0; i < n; i++)
            {
                docs.Add(new PickedDocument(Str(), Str(), Str(), U64()));
            }

            return new PickOutcome(shown, docs);
        }

        private DialogBody DialogBodyOf()
        {
            var type = U16();
            var body = new Reader(Take((int)Math.Min(U32(), (uint)int.MaxValue)));
            DialogBody d = type switch
            {
                DialogType.Permission => new DialogBody.Permission(body.Str(), body.StrList(), body.Bool(), (WindowsLocation)body.U8()),
                DialogType.Crash => new DialogBody.Crash(body.U32(), body.U32(), body.Str(), !body.AtEnd && body.Bool(), body.AtEnd ? string.Empty : body.Str(), !body.AtEnd && body.Bool()),
                DialogType.FilePicker => new DialogBody.FilePicker((PickerMode)body.U8(), body.StrList(), body.StrList(), body.Bool(), body.Str(), body.Str()),
                DialogType.CameraSource => new DialogBody.CameraSource(body.Str()),
                DialogType.Chooser => body.ChooserOf(),
                DialogType.Accounts => new DialogBody.Accounts(body.StrList(), body.StrList()),
                DialogType.AccountAccess => new DialogBody.AccountAccess(body.Str(), body.Str()),
                DialogType.MediaRequest => new DialogBody.MediaRequest((MediaAction)body.U8(), body.U32(), body.StrList()),
                DialogType.WifiJoin => body.WifiJoinOf(),
                DialogType.TakePicture => new DialogBody.TakePicture(body.Str(), body.Bool()),
                DialogType.FrameImage => new DialogBody.FrameImage(body.Str(), body.U32(), body.U32()),
                DialogType.SignInOffer => new DialogBody.SignInOffer(body.I32(), body.I32(), body.U32(), body.U32(), body.Bool(), body.StrList()),
                DialogType.SavePassword => new DialogBody.SavePassword(body.Str(), body.Bool()),
                DialogType.Install => body.InstallOf(),
                DialogType.InstallSet => body.InstallSetOf(),
                DialogType.Uninstall => new DialogBody.Uninstall(body.Str(), body.Str(), body.Str()),
                DialogType.InstallFailed => new DialogBody.InstallFailed(body.Str(), body.Str(), body.Str(), body.I32()),
                _ => new DialogBody.Unknown(type),
            };
            if (d is not DialogBody.Unknown)
            {
                body.End();
            }

            return d;
        }

        private DialogBody.Install InstallOf() =>
            new(Str(), Str(), Str(), Str(), U64(), Str(), U64(), StrList(), StrList(), U64(), Str());

        private DialogBody.InstallSet InstallSetOf()
        {
            var apps = new List<DialogBody.Install>();
            for (var n = U32(); n > 0; n--)
            {
                apps.Add(InstallOf());
            }

            return new DialogBody.InstallSet(apps);
        }

        private DialogBody.WifiJoin WifiJoinOf()
        {
            var networks = new List<WifiJoinNetwork>();
            for (var n = U32(); n > 0; n--)
            {
                networks.Add(new WifiJoinNetwork(Str(), Bool(), U8()));
            }

            return new DialogBody.WifiJoin(networks, Bool());
        }

        private DialogBody.Chooser ChooserOf()
        {
            var title = Str();
            var always = Bool();
            var targets = new List<ChooserTarget>();
            for (var n = U32(); n > 0; n--)
            {
                targets.Add(new ChooserTarget(Str(), Str(), Str(), Str(), Str()));
            }

            return new DialogBody.Chooser(title, targets, always);
        }

        public readonly bool AtEnd => _rest.IsEmpty;

        /// <summary>Bytes: a u32 length, then the bytes.</summary>
        public byte[] Bytes() => Take(checked((int)Math.Min(U32(), (uint)int.MaxValue))).ToArray();

        public readonly void End()
        {
            if (!_rest.IsEmpty)
            {
                throw new SysdProtocolException("message has trailing bytes");
            }
        }

        private ReadOnlySpan<byte> Take(int n)
        {
            if (_rest.Length < n)
            {
                throw new SysdProtocolException("message is truncated");
            }

            var taken = _rest[..n];
            _rest = _rest[n..];
            return taken;
        }
    }
}

/// <summary>A request to sysd; the properties a kind does not use stay at their defaults.</summary>
public sealed record SysdRequest(ushort Kind, string? Package = null)
{
    public string? Activity { get; init; }

    public IReadOnlyList<string>? Paths { get; init; }

    public string? Locale { get; init; }

    public bool KeepData { get; init; }

    /// <summary>ClearPackageData: only the cache directories.</summary>
    public bool CacheOnly { get; init; }

    public ulong Epoch { get; init; }

    public ulong After { get; init; }

    public uint TimeoutMs { get; init; }

    /// <summary>WaitInstall and CancelInstall: the install's handle.</summary>
    public ulong InstallId { get; init; }

    /// <summary>BeginInstallDeletingData: the version of the kept data the user agreed to delete.</summary>
    public ulong DataVersionCode { get; init; }

    /// <summary>WaitInstall: the sequence number of the last progress seen (0 for none); WaitGoogleAccount: the last state's.</summary>
    public uint Sequence { get; init; }

    /// <summary>SetInstallerSource: the user's choice.</summary>
    public InstallerChoice InstallerChoice { get; init; }

    /// <summary>SetAppLinks: the user's choice.</summary>
    public LinkChoice LinkChoice { get; init; }

    /// <summary>SetPermission: the permission group or special app access.</summary>
    public string? Permission { get; init; }

    /// <summary>SetPermission: whether the user allows it.</summary>
    public bool Allowed { get; init; }

    /// <summary>The saved password requests after ListPasswords: what they carry.</summary>
    public PasswordArguments? Passwords { get; init; }

    /// <summary>SaveAppData and RestoreAppData: the file and its password.</summary>
    public BackupArguments? Backup { get; init; }

    /// <summary>WaitBackup and CancelBackup: which job.</summary>
    public ulong BackupJob { get; init; }

    /// <summary>RemoveAccount and HideAccount: which one.</summary>
    public UserAccount? Account { get; init; }

    /// <summary>SetGoogleTier: the user's choice.</summary>
    public GoogleTier Tier { get; init; }

    public IReadOnlyList<MissingFunction>? Entries { get; init; }

    public ulong DialogId { get; init; }

    public ushort Choice { get; init; }

    public DialogBody? Dialog { get; init; }

    /// <summary>SetManualLocation: the location, or null to remove it.</summary>
    public ManualLocation? Location { get; init; }

    public static SysdRequest Ping { get; } = new(SysdWire.Kind.Ping);

    public static SysdRequest Status { get; } = new(SysdWire.Kind.Status);

    public static SysdRequest ListPackages { get; } = new(SysdWire.Kind.ListPackages);

    public static SysdRequest StartPackage(string package) => new(SysdWire.Kind.StartPackage, package);

    public static SysdRequest FocusWindow(string package) => new(SysdWire.Kind.FocusWindow, package);

    public static SysdRequest StartActivity(string package, string activity) =>
        new(SysdWire.Kind.StartActivity, package) { Activity = activity };

    public static SysdRequest InspectPackage(IReadOnlyList<string> paths, string locale) =>
        new(SysdWire.Kind.InspectPackage) { Paths = paths, Locale = locale };

    public static SysdRequest InstallPackage(IReadOnlyList<string> paths) => new(SysdWire.Kind.InstallPackage) { Paths = paths };

    public static SysdRequest BeginInstall(IReadOnlyList<string> paths) => new(SysdWire.Kind.BeginInstall) { Paths = paths };

    public static SysdRequest BeginInstallDeletingData(IReadOnlyList<string> paths, ulong dataVersionCode) =>
        new(SysdWire.Kind.BeginInstallDeletingData) { Paths = paths, DataVersionCode = dataVersionCode };

    public static SysdRequest WaitInstall(ulong install, uint after, uint timeoutMs) =>
        new(SysdWire.Kind.WaitInstall) { InstallId = install, Sequence = after, TimeoutMs = timeoutMs };

    public static SysdRequest CancelInstall(ulong install) => new(SysdWire.Kind.CancelInstall) { InstallId = install };

    public static SysdRequest GetInstallerSource(string package) => new(SysdWire.Kind.GetInstallerSource, package);

    public static SysdRequest SetInstallerSource(string package, InstallerChoice choice) =>
        new(SysdWire.Kind.SetInstallerSource, package) { InstallerChoice = choice };

    public static SysdRequest GetDesktopShortcut(string package) => new(SysdWire.Kind.GetDesktopShortcut, package);

    public static SysdRequest SetDesktopShortcut(string package, bool on) =>
        new(SysdWire.Kind.SetDesktopShortcut, package) { Allowed = on };

    public static SysdRequest GetPermissions(string package) => new(SysdWire.Kind.GetPermissions, package);

    public static SysdRequest SetPermission(string package, string name, bool allowed) =>
        new(SysdWire.Kind.SetPermission, package) { Permission = name, Allowed = allowed };

    public static SysdRequest GetAppLinks(string package) => new(SysdWire.Kind.GetAppLinks, package);

    /// <summary>SetAppProxy's proxy.</summary>
    public AppProxy? Proxy { get; init; }

    /// <summary>SetAppAdapter's adapter.</summary>
    public string? Adapter { get; init; }

    public static SysdRequest GetAppNetwork(string package) => new(SysdWire.Kind.GetAppNetwork, package);

    public static SysdRequest SetAppProxy(string package, AppProxy proxy) => new(SysdWire.Kind.SetAppProxy, package) { Proxy = proxy };

    public static SysdRequest SetAppAdapter(string package, string id, bool fallBack) =>
        new(SysdWire.Kind.SetAppAdapter, package) { Adapter = id, Allowed = fallBack };

    public static SysdRequest GetSiteLinks(string package) => new(SysdWire.Kind.GetSiteLinks, package);

    public static SysdRequest SetSiteLinks(string package, bool on) => new(SysdWire.Kind.SetSiteLinks, package) { Allowed = on };

    public static SysdRequest CheckSiteLinks(string package) => new(SysdWire.Kind.CheckSiteLinks, package);

    public static SysdRequest SetAppLinks(string package, LinkChoice choice) =>
        new(SysdWire.Kind.SetAppLinks, package) { LinkChoice = choice };

    public static SysdRequest ListRunningApps() => new(SysdWire.Kind.ListRunningApps);

    public static SysdRequest StopApp(string package) => new(SysdWire.Kind.StopApp, package);

    public static SysdRequest UninstallPackage(string package, bool keepData) =>
        new(SysdWire.Kind.UninstallPackage, package) { KeepData = keepData };

    public static SysdRequest ClearPackageData(string package, bool cacheOnly) =>
        new(SysdWire.Kind.ClearPackageData, package) { CacheOnly = cacheOnly };

    public static SysdRequest ListPackageInfo(string locale) => new(SysdWire.Kind.ListPackageInfo) { Locale = locale };

    public static SysdRequest WaitEvents(ulong epoch, ulong after, uint timeoutMs) =>
        new(SysdWire.Kind.WaitEvents) { Epoch = epoch, After = after, TimeoutMs = timeoutMs };

    public static SysdRequest GetMissingFunctions(string package) => new(SysdWire.Kind.GetMissingFunctions, package);

    public static SysdRequest ReportMissingFunctions(IReadOnlyList<MissingFunction> entries) =>
        new(SysdWire.Kind.ReportMissingFunctions) { Entries = entries };

    public static SysdRequest WaitDialog(string locale, uint timeoutMs) =>
        new(SysdWire.Kind.WaitDialog) { Locale = locale, TimeoutMs = timeoutMs };

    public static SysdRequest DialogShown(ulong id) => new(SysdWire.Kind.DialogShown) { DialogId = id };

    public static SysdRequest FinishDialog(ulong id, ushort choice) => new(SysdWire.Kind.FinishDialog) { DialogId = id, Choice = choice };

    public static SysdRequest RequestDialog(string package, DialogBody dialog, uint timeoutMs) =>
        new(SysdWire.Kind.RequestDialog, package) { Dialog = dialog, TimeoutMs = timeoutMs };

    public static SysdRequest FinishPicker(ulong id, IReadOnlyList<string> paths) =>
        new(SysdWire.Kind.FinishPicker) { DialogId = id, Paths = paths };

    /// <summary>The accounts of the user's apps and the Google account (0x00E0, ADR 0245).</summary>
    public static SysdRequest ListAccounts(string locale) => new(SysdWire.Kind.ListAccounts) { Locale = locale };

    public static SysdRequest RemoveAccount(UserAccount account) => new(SysdWire.Kind.RemoveAccount) { Account = account };

    public static SysdRequest HideAccount(UserAccount account, string package) => new(SysdWire.Kind.HideAccount, package) { Account = account };

    /// <summary>Whether the app lets its data be saved (CheckBackup, 0x0100, ADR 0263).</summary>
    public static SysdRequest CheckBackup(string package) => new(SysdWire.Kind.CheckBackup, package);

    public static SysdRequest SaveAppData(string package, string path, byte[] password) =>
        new(SysdWire.Kind.SaveAppData, package) { Backup = new() { Path = path, Password = password } };

    public static SysdRequest RestoreAppData(string package, string path, byte[] password) =>
        new(SysdWire.Kind.RestoreAppData, package) { Backup = new() { Path = path, Password = password } };

    public static SysdRequest WaitBackup(ulong job, uint after, uint timeoutMs) =>
        new(SysdWire.Kind.WaitBackup) { BackupJob = job, Sequence = after, TimeoutMs = timeoutMs };

    public static SysdRequest CancelBackup(ulong job) => new(SysdWire.Kind.CancelBackup) { BackupJob = job };

    /// <summary>The saved sign-ins, without passwords (ListPasswords, 0x00D0, ADR 0208).</summary>
    public static SysdRequest ListPasswords(string locale) => new(SysdWire.Kind.ListPasswords) { Locale = locale };

    public static SysdRequest SetPasswordsEnabled(bool enabled) =>
        new(SysdWire.Kind.SetPasswordsEnabled) { Passwords = new() { Enabled = enabled } };

    /// <summary>One password, after Windows Hello over <paramref name="window"/> (RevealPassword, 0x00D2).</summary>
    public static SysdRequest RevealPassword(ulong id, ulong window) =>
        new(SysdWire.Kind.RevealPassword) { Passwords = new() { Ids = [id], Window = window } };

    public static SysdRequest CopyPassword(ulong id, ulong window) =>
        new(SysdWire.Kind.CopyPassword) { Passwords = new() { Ids = [id], Window = window } };

    /// <summary>A null password stays as it is (EditPassword, 0x00D4).</summary>
    public static SysdRequest EditPassword(ulong id, string user, string? password) =>
        new(SysdWire.Kind.EditPassword) { Passwords = new() { Ids = [id], User = user, Password = password } };

    public static SysdRequest DeletePasswords(IReadOnlyList<ulong> ids) =>
        new(SysdWire.Kind.DeletePasswords) { Passwords = new() { Ids = ids } };

    public static SysdRequest AllowSavingPasswords(ulong id) =>
        new(SysdWire.Kind.AllowSavingPasswords) { Passwords = new() { Ids = [id] } };

    /// <summary>The Google account and tier (GetGoogleAccount, 0x0080).</summary>
    public static SysdRequest GetGoogleAccount { get; } = new(SysdWire.Kind.GetGoogleAccount);

    /// <summary>Opens Google's sign-in page (BeginGoogleSignIn, 0x0081).</summary>
    public static SysdRequest BeginGoogleSignIn { get; } = new(SysdWire.Kind.BeginGoogleSignIn);

    /// <summary>Closes the running sign-in (CancelGoogleSignIn, 0x0082).</summary>
    public static SysdRequest CancelGoogleSignIn { get; } = new(SysdWire.Kind.CancelGoogleSignIn);

    /// <summary>Removes the account; microG stays as the user chose it (GoogleSignOut, 0x0083).</summary>
    public static SysdRequest GoogleSignOut { get; } = new(SysdWire.Kind.GoogleSignOut);

    /// <summary>The state once its sequence number is past <paramref name="after"/>, or after the timeout (WaitGoogleAccount, 0x0084).</summary>
    public static SysdRequest WaitGoogleAccount(uint after, uint timeoutMs) =>
        new(SysdWire.Kind.WaitGoogleAccount) { Sequence = after, TimeoutMs = timeoutMs };

    /// <summary>The user's choice of what runs: no Google services or microG (SetGoogleTier, 0x0085, ADR 0182).</summary>
    public static SysdRequest SetGoogleTier(GoogleTier tier) => new(SysdWire.Kind.SetGoogleTier) { Tier = tier };

    /// <summary>What Windows can tell, and the locations chosen for <paramref name="package"/> and all apps.</summary>
    public static SysdRequest GetLocationSettings(string package) => new(SysdWire.Kind.GetLocationSettings, package);

    /// <summary>Serves <paramref name="location"/> to the package (all apps when empty); null removes it.</summary>
    public static SysdRequest SetManualLocation(string package, ManualLocation? location) =>
        new(SysdWire.Kind.SetManualLocation, package) { Location = location };
}

/// <summary>A response from sysd.</summary>
public abstract record SysdResponse
{
    private SysdResponse()
    {
    }

    public sealed record Pong(ushort Protocol) : SysdResponse;

    public sealed record StatusReply(SysdStatus Status) : SysdResponse;

    public sealed record Started(uint HostPid, bool AlreadyRunning) : SysdResponse;

    public sealed record Focused : SysdResponse;

    public sealed record Packages(IReadOnlyList<string> Names) : SysdResponse
    {
        public bool Equals(Packages? other) => other is not null && Names.SequenceEqual(other.Names);

        public override int GetHashCode() => Names.Count;
    }

    public sealed record Details(PackageDetails Value) : SysdResponse;

    public sealed record Installed(InstallOutcome Value) : SysdResponse;

    public sealed record Uninstalled : SysdResponse;

    /// <summary>ClearPackageData's answer: the bytes of the files deleted.</summary>
    public sealed record DataCleared(ulong FreedBytes) : SysdResponse;

    public sealed record PackageInfos(IReadOnlyList<PackageInfo> Value) : SysdResponse
    {
        public bool Equals(PackageInfos? other) => other is not null && Value.SequenceEqual(other.Value);

        public override int GetHashCode() => Value.Count;
    }

    public sealed record Events(SysdEventBatch Value) : SysdResponse;

    public sealed record MissingFunctions(MissingFunctionReport Value) : SysdResponse;

    public sealed record Reported : SysdResponse;

    public sealed record Dialogs(DialogBatch Value) : SysdResponse;

    public sealed record DialogShownNoted : SysdResponse;

    public sealed record DialogFinished : SysdResponse;

    public sealed record DialogResult(DialogOutcome Value) : SysdResponse;

    public sealed record PickResult(PickOutcome Value) : SysdResponse;

    /// <summary>GetLocationSettings' answer (0x8040).</summary>
    public sealed record Location(LocationSettings Value) : SysdResponse;

    /// <summary>SetManualLocation's answer (0x8041).</summary>
    public sealed record ManualLocationSet : SysdResponse;

    /// <summary>BeginInstall's answer (0x8060): the install's handle.</summary>
    public sealed record InstallBegun(ulong Install) : SysdResponse;

    /// <summary>WaitInstall's answer while the install runs (0x8061).</summary>
    public sealed record Progress(InstallProgress Value) : SysdResponse;

    /// <summary>CancelInstall's answer (0x8062): false when the install can no longer be stopped.</summary>
    public sealed record InstallCancelNoted(bool Cancelling) : SysdResponse;

    /// <summary>GetInstallerSource's and SetInstallerSource's answer (0x8070).</summary>
    public sealed record InstallerSource(InstallerSourceInfo Value) : SysdResponse;

    /// <summary>GetDesktopShortcut's and SetDesktopShortcut's answer (0x8072).</summary>
    public sealed record DesktopShortcut(DesktopShortcutInfo Value) : SysdResponse;

    /// <summary>GetAppNetwork's, SetAppProxy's and SetAppAdapter's answer (0x80F0).</summary>
    public sealed record AppNetwork(AppNetworkInfo Value) : SysdResponse;

    /// <summary>GetSiteLinks's, SetSiteLinks's and CheckSiteLinks's answer (0x8093).</summary>
    public sealed record SiteLinks(SiteLinksInfo Value) : SysdResponse;

    /// <summary>GetAppLinks's and SetAppLinks's answer (0x8090).</summary>
    public sealed record AppLinks(AppLinksInfo Value) : SysdResponse;

    /// <summary>ListRunningApps's and StopApp's answer (0x80C0): every app that runs.</summary>
    public sealed record RunningApps(IReadOnlyList<RunningApp> Apps) : SysdResponse
    {
        public bool Equals(RunningApps? other) => other is not null && Apps.SequenceEqual(other.Apps);

        public override int GetHashCode() => Apps.Count;
    }

    /// <summary>GetPermissions's and SetPermission's answer (0x80B0).</summary>
    public sealed record Permissions(IReadOnlyList<PermissionSetting> Value) : SysdResponse
    {
        public bool Equals(Permissions? other) => other is not null && Value.SequenceEqual(other.Value);

        public override int GetHashCode() => Value.Count;
    }

    /// <summary>ListAccounts's answer (0x80E0).</summary>
    public sealed record Accounts(IReadOnlyList<AccountEntry> Entries) : SysdResponse;

    /// <summary>The account was removed, or taken back (0x80E1).</summary>
    public sealed record AccountsChanged : SysdResponse;

    /// <summary>CheckBackup's answer (0x8100).</summary>
    public sealed record BackupPossible : SysdResponse;

    /// <summary>The answer to SaveAppData and RestoreAppData (0x8101).</summary>
    public sealed record BackupBegun(ulong Job) : SysdResponse;

    /// <summary>WaitBackup's answer while the job runs (0x8102).</summary>
    public sealed record BackupProgressed(BackupProgress Value) : SysdResponse;

    /// <summary>The data is in the file (0x8103). <paramref name="LeftOut"/>: links and sockets, which no backup contains.</summary>
    public sealed record AppDataSaved(ulong Files, ulong Bytes, ulong FileSize, ulong LeftOut) : SysdResponse;

    /// <summary>The app has the data of the backup (0x8104).</summary>
    public sealed record AppDataRestored(ulong Files, ulong Bytes, BackupKeys Keys, uint MissingKeys) : SysdResponse;

    /// <summary>CancelBackup's answer (0x8105): false when the job can no longer be stopped.</summary>
    public sealed record BackupCancelNoted(bool Cancelling) : SysdResponse;

    /// <summary>ListPasswords's answer (0x80D0).</summary>
    public sealed record Passwords(PasswordList Value) : SysdResponse;

    public sealed record PasswordsChanged : SysdResponse;

    /// <summary>RevealPassword's answer (0x80D2); its text does not say the password.</summary>
    public sealed record PasswordRevealed(string Password) : SysdResponse
    {
        public override string ToString() => "PasswordRevealed";
    }

    /// <summary>The user was not verified: Windows Hello's outcome (0x80D3).</summary>
    public sealed record PasswordNotVerified(byte Outcome) : SysdResponse;

    /// <summary>The answer to every Google account request (0x8080).</summary>
    public sealed record GoogleAccount(GoogleAccountState Value) : SysdResponse;

    public sealed record Error(SysdErrorCode Code, string Message) : SysdResponse;
}

/// <summary>The wire protocol was violated (bad frame, bad body, wrong id).</summary>
public class SysdProtocolException(string message) : Exception(message);

/// <summary>The service closed the connection.</summary>
public sealed class SysdConnectionClosedException(bool beforeFrame)
    : SysdProtocolException(beforeFrame ? "the service closed the connection" : "the service closed the connection in the middle of a message")
{
    /// <summary>True when the connection closed cleanly between frames.</summary>
    public bool BeforeFrame { get; } = beforeFrame;
}
