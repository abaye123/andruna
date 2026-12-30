namespace Andruna.Manager.Core.Sysd;

/// <summary>The user's "installed from Google Play" choice for an app (ADR 0174).</summary>
public enum InstallerChoice : byte
{
    /// <summary>No choice: Andruna's curated list decides.</summary>
    Default = 0,

    /// <summary>Set as installed from Google Play.</summary>
    On = 1,

    /// <summary>Turned off, also for an app on the list.</summary>
    Off = 2,
}

/// <summary>
/// Body of the DesktopShortcut response (0x8072, ADR 0243): whether the app
/// can have a shortcut on the desktop, and whether it has one.
/// </summary>
public sealed record DesktopShortcutInfo(bool Available, bool Present);

/// <summary>
/// Body of the InstallerSource response (0x8070): the user's choice,
/// whether Andruna's curated list names the package with its signing
/// certificate, the package's version code and the SHA-256 digests of its
/// signing certificates, lowercase hex, comma-separated.
/// </summary>
public sealed record InstallerSourceInfo(InstallerChoice Choice, bool Listed, ulong VersionCode, string Signers)
{
    /// <summary>Whether the app is reported as installed from Google Play now.</summary>
    public bool Applies => Choice == InstallerChoice.On || (Choice == InstallerChoice.Default && Listed);

    /// <summary>The first signing certificate's digest, or an empty string.</summary>
    public string FirstSigner => Signers.Split(',', StringSplitOptions.RemoveEmptyEntries).FirstOrDefault() ?? string.Empty;
}

/// <summary>How an app's process runs (proto/running.rs, ADR 0187).</summary>
public enum RunState : byte
{
    /// <summary>It has a window.</summary>
    Window = 1,

    /// <summary>It has none and works on: it plays, downloads or answers another app.</summary>
    Background = 2,

    /// <summary>Nobody needs it; it is kept for a while so that the app opens fast.</summary>
    Cached = 3,
}

/// <summary>One app that runs.</summary>
public sealed record RunningApp(string Package, RunState State);

/// <summary>Whether links in the browser may open an app (proto/links.rs, ADR 0199).</summary>
public enum LinkChoice : byte
{
    /// <summary>The user was not asked yet: they do not.</summary>
    Undecided = 0,
    On = 1,
    Off = 2,
}

/// <summary>What Windows does with the links of a scheme.</summary>
public enum LinkState : byte
{
    /// <summary>They do not open the app.</summary>
    Off = 0,

    /// <summary>They open the app.</summary>
    Registered = 1,

    /// <summary>Windows or another program has them; Andruna leaves them alone.</summary>
    Taken = 2,
}

/// <summary>One URI scheme of an app's links.</summary>
public sealed record AppLink(string Scheme, LinkState State);

/// <summary>Which proxy an app uses (ADR 0250).</summary>
public enum ProxyMode : byte
{
    /// <summary>The one in Windows' settings.</summary>
    Windows = 0,
    None = 1,

    /// <summary>One the user entered for the app.</summary>
    Own = 2,

    /// <summary>The choice cannot be read any more: the app is refused until the user chooses again.</summary>
    Unreadable = 3,
}

/// <summary>What an app's own proxy speaks (ADR 0289).</summary>
public enum ProxyKind : byte
{
    Http = 0,
    Socks5 = 1,
}

/// <summary>
/// The proxy the user chose; a null password keeps the one there is. Never printed with it. With
/// <paramref name="All"/> also the connections the app opens itself go through it, or nowhere.
/// </summary>
public sealed record AppProxy(
    ProxyMode Mode, string Host, ushort Port, string User, string? Password, ProxyKind Kind = ProxyKind.Http, bool All = false)
{
    public override string ToString() => $"AppProxy {Mode}";
}

/// <summary>A connected network adapter of the PC, with Windows' name.</summary>
public sealed record AdapterInfo(string Id, string Name);

/// <summary>Body of the AppNetwork response (0x80F0). An empty adapter is the one Windows chooses.</summary>
public sealed record AppNetworkInfo(
    ProxyMode Mode, string Host, ushort Port, string User, bool HasPassword,
    string Adapter, string AdapterName, bool FallBack, bool Connected, IReadOnlyList<AdapterInfo> Adapters,
    ProxyKind Kind = ProxyKind.Http, bool All = false)
{
    public bool Equals(AppNetworkInfo? o) =>
        o is not null && (Mode, Host, Port, User, HasPassword) == (o.Mode, o.Host, o.Port, o.User, o.HasPassword)
        && (Kind, All) == (o.Kind, o.All)
        && (Adapter, AdapterName, FallBack, Connected) == (o.Adapter, o.AdapterName, o.FallBack, o.Connected)
        && Adapters.SequenceEqual(o.Adapters);

    public override int GetHashCode() => HashCode.Combine(Mode, Host, Port, Adapter);
}

/// <summary>What a website said about the app (ADR 0249).</summary>
public enum SiteState : byte
{
    /// <summary>It was not read yet.</summary>
    Unchecked = 0,

    /// <summary>It names the app: its links open the app.</summary>
    Verified = 1,

    /// <summary>It does not name the app.</summary>
    Refused = 2,

    /// <summary>It could not be read.</summary>
    Unread = 3,
}

/// <summary>A host whose links an app wants; "*." in front: also those below it.</summary>
public sealed record SiteLink(string Host, SiteState State);

/// <summary>Body of the SiteLinks response (0x8093): the switch, whether the sites are being read, and what they said.</summary>
public sealed record SiteLinksInfo(bool On, bool Checking, IReadOnlyList<SiteLink> Links)
{
    public bool Equals(SiteLinksInfo? other) =>
        other is not null && On == other.On && Checking == other.Checking && Links.SequenceEqual(other.Links);

    public override int GetHashCode() => Links.Count;
}

/// <summary>Body of the AppLinks response (0x8090): the user's choice and the app's schemes.</summary>
public sealed record AppLinksInfo(LinkChoice Choice, IReadOnlyList<AppLink> Links)
{
    public bool Equals(AppLinksInfo? other) => other is not null && Choice == other.Choice && Links.SequenceEqual(other.Links);

    public override int GetHashCode() => Links.Count;
}

/// <summary>What the user decided about a permission (proto/permissions.rs, ADR 0203).</summary>
public enum PermissionState : byte
{
    /// <summary>Not allowed, or not asked yet.</summary>
    Off = 0,
    On = 1,

    /// <summary>Allowed until the app's process ends.</summary>
    Once = 2,

    /// <summary>Allowed here, but turned off for every app in Windows' privacy settings (contacts, ADR 0231).</summary>
    OnButOffInWindows = 3,
}

/// <summary>
/// One permission group (<c>android.permission-group.CAMERA</c>) or special
/// app access (<c>android.permission.SYSTEM_ALERT_WINDOW</c>) of an app.
/// </summary>
public sealed record PermissionSetting(string Name, PermissionState State);

/// <summary>Body of the Status response (kind 0x8002).</summary>
public sealed record SysdStatus(
    uint Pid,
    ulong UptimeMs,
    uint Connections,
    uint Hosts,
    ulong IdleTimeoutMs,
    string Version);

/// <summary>
/// One installed package as the library shows it. <see cref="Info"/> holds
/// what ListPackageInfo (0x0009) reported, or is null when sysd reports only
/// names (ListPackages, 0x0005).
/// </summary>
public sealed record PackageSummary(string Name, PackageInfo? Info = null);

/// <summary>One installed package, as ListPackageInfo (0x8009) reports it.</summary>
public sealed record PackageInfo(
    string Package,
    string Label,
    ulong VersionCode,
    string VersionName,
    string IconIcoPath,
    string IconPngPath,
    IReadOnlyList<string> LauncherActivities,
    ulong InstalledMs,
    ulong SizeBytes,
    string AppUserModelId)
{
    public bool Equals(PackageInfo? other) => other is not null &&
        (Package, Label, VersionCode, VersionName, IconIcoPath, IconPngPath, InstalledMs, SizeBytes, AppUserModelId) ==
        (other.Package, other.Label, other.VersionCode, other.VersionName, other.IconIcoPath, other.IconPngPath, other.InstalledMs, other.SizeBytes, other.AppUserModelId) &&
        LauncherActivities.SequenceEqual(other.LauncherActivities);

    public override int GetHashCode() => Package.GetHashCode(StringComparison.Ordinal);
}

/// <summary>What InspectPackage (0x8006) reports about package files before they are installed (P-12).</summary>
public sealed record PackageDetails(
    string Package,
    ulong VersionCode,
    string VersionName,
    string Label,
    uint MinSdk,
    uint TargetSdk,
    string SignerSha256,
    byte SignatureScheme,
    IReadOnlyList<string> Permissions,
    IReadOnlyList<string> NativeAbis,
    string SelectedAbi,
    ulong InstalledVersionCode,
    string IconPngPath,
    IReadOnlyList<string>? LinkSchemes = null,
    ulong NewerDataVersionCode = 0,
    string NewerDataVersionName = "")
{
    /// <summary>The user kept the app's data when it was removed, and it is of a newer version than this one: it has to be deleted for the install.</summary>
    public bool HasNewerData => NewerDataVersionCode != 0;

    /// <summary>The URI schemes of links in a browser that can open the app (ADR 0199).</summary>
    public IReadOnlyList<string> Links => LinkSchemes ?? [];

    public bool Equals(PackageDetails? other) => other is not null &&
        (Package, VersionCode, VersionName, Label, MinSdk, TargetSdk, SignerSha256, SignatureScheme, SelectedAbi, InstalledVersionCode, IconPngPath) ==
        (other.Package, other.VersionCode, other.VersionName, other.Label, other.MinSdk, other.TargetSdk, other.SignerSha256, other.SignatureScheme, other.SelectedAbi, other.InstalledVersionCode, other.IconPngPath) &&
        Permissions.SequenceEqual(other.Permissions) && NativeAbis.SequenceEqual(other.NativeAbis) &&
        Links.SequenceEqual(other.Links) &&
        (NewerDataVersionCode, NewerDataVersionName) == (other.NewerDataVersionCode, other.NewerDataVersionName);

    public override int GetHashCode() => Package.GetHashCode(StringComparison.Ordinal);
}

/// <summary>How the compile step of an install ended; the package is installed in every case.</summary>
public enum CompileStatus : byte
{
    Compiled = 0,
    NoCode = 1,
    Unavailable = 2,
    Failed = 3,
}

/// <summary>The result of InstallPackage (0x8007).</summary>
public sealed record InstallOutcome(
    string Package,
    ulong VersionCode,
    string VersionName,
    bool Updated,
    CompileStatus Compile,
    string CompileMessage,
    uint Shortcuts);

/// <summary>The step an install is in (proto/install.rs), in the order the steps run.</summary>
public enum InstallProgressStage : byte
{
    /// <summary>Another install or uninstall runs; this one waits.</summary>
    Waiting = 0,

    /// <summary>The files are copied in (bytes of the given files).</summary>
    Copying = 1,

    /// <summary>The APKs are read and their signatures verified (bytes; no fraction for one APK).</summary>
    Verifying = 2,

    /// <summary>Native libraries are extracted (uncompressed bytes).</summary>
    ExtractingLibraries = 3,

    /// <summary>dex2oat compiles the code; it reports no fraction.</summary>
    Compiling = 4,

    /// <summary>The package is moved into place and recorded; it can no longer be cancelled.</summary>
    Registering = 5,

    /// <summary>Installed; the result follows.</summary>
    Finished = 6,
}

/// <summary>
/// How far a running install is (InstallProgress, 0x8061): <see cref="Done"/> of
/// <see cref="Total"/> in the stage's unit; <see cref="Total"/> 0 when the stage
/// cannot tell.
/// </summary>
public sealed record InstallProgress(uint Sequence, InstallProgressStage Stage, ulong Done, ulong Total, bool Cancellable);

/// <summary>One entry of the missing-function counters (0x8011): <c>&lt;area&gt;:&lt;entry point&gt;</c> and how often it was called.</summary>
public sealed record MissingFunction(string Name, ulong Calls);

/// <summary>The counters of one package, most-called first; <see cref="UpdatedMs"/> is 0 when none were recorded.</summary>
public sealed record MissingFunctionReport(ulong UpdatedMs, IReadOnlyList<MissingFunction> Entries)
{
    public bool Equals(MissingFunctionReport? other) => other is not null && UpdatedMs == other.UpdatedMs && Entries.SequenceEqual(other.Entries);

    public override int GetHashCode() => UpdatedMs.GetHashCode();
}

/// <summary>PNG bytes, compared by content.</summary>
public sealed record PngImage(byte[] Bytes)
{
    public bool Equals(PngImage? other) => other is not null && Bytes.AsSpan().SequenceEqual(other.Bytes);

    public override int GetHashCode() => Bytes.Length;
}

/// <summary>A picture, a PNG or JPEG, compared by content.</summary>
public sealed record PictureImage(byte[] Bytes)
{
    public bool Equals(PictureImage? other) => other is not null && Bytes.AsSpan().SequenceEqual(other.Bytes);

    public override int GetHashCode() => Bytes.Length;
}

/// <summary>A notification's progress bar: the part done (0 to 1), or null for work of unknown length.</summary>
public sealed record NotificationProgress(double? Value);

/// <summary>
/// A button of a notification (ADR 0207): its <paramref name="Index"/> in
/// the app's list and the <paramref name="Key"/> that tells it from another
/// action there, which a press names; <paramref name="Reply"/> is the label
/// of the text the user types for it, null for none.
/// </summary>
public sealed record NotificationAction(byte Index, uint Key, string Title, string? Reply = null);

/// <summary>A list compared by content, for records.</summary>
public sealed class ValueList<T>(params T[] items) : IReadOnlyList<T>, IEquatable<ValueList<T>>
{
    public static ValueList<T> Empty { get; } = new();

    public int Count => items.Length;

    public T this[int index] => items[index];

    public bool Equals(ValueList<T>? other) => other is not null && this.SequenceEqual(other);

    public override bool Equals(object? obj) => Equals(obj as ValueList<T>);

    public override int GetHashCode() => items.Length;

    public IEnumerator<T> GetEnumerator() => ((IEnumerable<T>)items).GetEnumerator();

    System.Collections.IEnumerator System.Collections.IEnumerable.GetEnumerator() => GetEnumerator();
}

/// <summary>An event from the sysd event stream (0x8010).</summary>
public abstract record SysdEvent(ulong Seq, ulong TimeMs)
{
    /// <summary>
    /// An app posted or updated a notification (type 1). <paramref name="Importance"/>
    /// is the channel's (Android's IMPORTANCE_*, 3 when sysd did not send it),
    /// <paramref name="Activity"/> the activity the click opens (empty: the
    /// launcher activity), <paramref name="Icon"/> the logo drawn from its icons,
    /// <paramref name="SubText"/> what the app shows beside its name, and
    /// <paramref name="AlertOnce"/> whether an update stays quiet (ADR 0096,
    /// 0200). <see cref="Actions"/> are its buttons.
    /// </summary>
    public sealed record NotificationPosted(ulong Seq, ulong TimeMs, string Package, int Id, string Tag, string Channel, string Title, string Text,
        byte Importance = NotificationPosted.DefaultImportance, string Activity = "", PngImage? Icon = null,
        string SubText = "", PictureImage? Picture = null, NotificationProgress? Progress = null, bool AlertOnce = false)
        : SysdEvent(Seq, TimeMs)
    {
        public const byte DefaultImportance = 3;

        public ValueList<NotificationAction> Actions { get; init; } = ValueList<NotificationAction>.Empty;
    }

    /// <summary>An app cancelled a notification (type 2).</summary>
    public sealed record NotificationRemoved(ulong Seq, ulong TimeMs, string Package, int Id, string Tag) : SysdEvent(Seq, TimeMs);

    /// <summary>An app's process ended abnormally (type 3).</summary>
    public sealed record AppCrashed(ulong Seq, ulong TimeMs, string Package, uint Pid, uint ExitCode, string Reason) : SysdEvent(Seq, TimeMs);

    /// <summary>An app started (<paramref name="Active"/>) or stopped using the microphone (type 4, ADR 0176).</summary>
    /// <summary>The app's own code opened the microphone past sysd, which ended the app.</summary>
    public sealed record MicrophoneBlocked(ulong Seq, ulong TimeMs, string Package) : SysdEvent(Seq, TimeMs);

    public sealed record MicrophoneInUse(ulong Seq, ulong TimeMs, string Package, bool Active) : SysdEvent(Seq, TimeMs);

    /// <summary>An event type this version does not know.</summary>
    public sealed record Unknown(ulong Seq, ulong TimeMs, ushort Type) : SysdEvent(Seq, TimeMs);
}

/// <summary>One answer to WaitEvents (0x8010).</summary>
public sealed record SysdEventBatch(ulong Epoch, ulong Next, bool Missed, IReadOnlyList<SysdEvent> Events)
{
    public bool Equals(SysdEventBatch? other) => other is not null &&
        (Epoch, Next, Missed) == (other.Epoch, other.Next, other.Missed) && Events.SequenceEqual(other.Events);

    public override int GetHashCode() => Next.GetHashCode();
}

/// <summary>
/// Reason codes of the Error response (kind 0x80FF). A code from a newer
/// server keeps its number and is not one of the named values; it is
/// treated as a failure.
/// </summary>
public enum SysdErrorCode : ushort
{
    UnsupportedVersion = 1,
    Malformed = 2,
    UnknownRequest = 3,
    InvalidPackageName = 4,
    NotInstalled = 5,
    NotRunning = 6,
    NoWindow = 7,
    HostStartFailed = 8,
    Busy = 9,
    Internal = 10,
    InvalidPackage = 11,
    InvalidSignature = 12,
    SignerMismatch = 13,
    IncompatibleAbi = 14,
    SdkTooNew = 15,
    Downgrade = 16,
    InvalidSplits = 17,
    InstallFailed = 18,
    EncryptedBundle = 19,
    MixedPackages = 20,
    MixedSigners = 21,
    MissingBase = 22,
    MissingSplits = 25,
    DuplicatePermission = 26,
    PermissionDowngrade = 27,
    KeptDataNewer = 28,
    NotPermitted = 32,
    SystemPackage = 33,
    BackupNotAllowed = 34,
    WrongPassword = 35,
    BackupDamaged = 36,
    NotABackup = 37,
    BackupOfOtherApp = 38,
    BackupOfOtherSigner = 39,
    BackupOfNewerVersion = 40,
    BackupNewerFormat = 41,
    NoSpace = 42,
    BackupFile = 43,
    AppDataInUse = 44,
    AppDataUnusable = 45,
    AppDataNotSettled = 46,
    NoDialogHost = 48,
    UnknownDialog = 49,
    InvalidChoice = 50,
    DialogTimedOut = 51,
    Cancelled = 23,
    UnknownInstall = 24,
}

public static class SysdErrorCodes
{
    public static SysdErrorCode FromWire(ushort code) => (SysdErrorCode)code;

    /// <summary>True for the codes this client knows.</summary>
    public static bool IsKnown(this SysdErrorCode code) =>
        code is >= SysdErrorCode.UnsupportedVersion and <= SysdErrorCode.KeptDataNewer or SysdErrorCode.NotPermitted or SysdErrorCode.SystemPackage
            or >= SysdErrorCode.BackupNotAllowed and <= SysdErrorCode.AppDataNotSettled
            or >= SysdErrorCode.NoDialogHost and <= SysdErrorCode.DialogTimedOut;
}

/// <summary>How a call to the service ended.</summary>
public enum SysdOutcome
{
    /// <summary>The service answered with a result.</summary>
    Ok,

    /// <summary>No service is listening on the pipe.</summary>
    NotRunning,

    /// <summary>The pipe is served by a process of another user; nothing was sent.</summary>
    WrongServerUser,

    /// <summary>The service answered, but not in the expected protocol.</summary>
    ProtocolError,

    /// <summary>The service answered with an Error response (<see cref="SysdResult{T}.ErrorCode"/>).</summary>
    ServiceError,
}

/// <summary>The value of a service call, or why there is none.</summary>
public sealed record SysdResult<T>(SysdOutcome Outcome, T? Value, string? Detail, SysdErrorCode? ErrorCode = null)
{
    public bool IsOk => Outcome == SysdOutcome.Ok;

    /// <summary>True when the service is too old to know the request: the feature is not available yet.</summary>
    public bool IsUnsupported => ErrorCode == SysdErrorCode.UnknownRequest;

    public static SysdResult<T> Ok(T value) => new(SysdOutcome.Ok, value, null);

    public static SysdResult<T> Fail(SysdOutcome outcome, string? detail, SysdErrorCode? code = null) =>
        new(outcome, default, detail, code);

    public SysdResult<TOther> Cast<TOther>() => new(Outcome, default, Detail, ErrorCode);
}
