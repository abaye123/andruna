namespace Andruna.Manager.Core.Sysd;

/// <summary>What an app asks to do with other apps' files (ADR 0255).</summary>
public enum MediaAction : byte
{
    Write = 0,
    Trash = 1,
    Untrash = 2,
    Favorite = 3,
    Unfavorite = 4,
    Delete = 5,
}

/// <summary>
/// The user's choice in a system dialog (FinishDialog, 0x0022), by dialog
/// type; 0 is always "closed without a choice" (crates/andruna-ipc,
/// proto/dialogs.rs, <c>choice</c>).
/// </summary>
public static class DialogChoice
{
    public const ushort Dismissed = 0;

    /// <summary>Permission: "Allow", or "While using the app" when one-time is offered.</summary>
    public const ushort Allow = 1;

    /// <summary>Permission: "Only this time".</summary>
    public const ushort AllowOnce = 2;

    /// <summary>Permission: "Don't allow".</summary>
    public const ushort Deny = 3;

    public const ushort CrashClose = 1;

    public const ushort CrashOpenAgain = 2;

    public const ushort CrashReport = 3;

    /// <summary>File picker: the user chose paths (only through FinishPicker, 0x0024, which carries them).</summary>
    public const ushort Picked = 1;

    /// <summary>Camera source (ADR 0175): "Use the camera".</summary>
    public const ushort CameraUse = 1;

    /// <summary>Camera source: "Choose an image" (sysd then queues a file picker).</summary>
    public const ushort CameraChooseImage = 2;

    /// <summary>Camera window (ADR 0240): "Choose an image". A picture is reported with its path (FinishPicker).</summary>
    public const ushort PictureChooseImage = 2;

    /// <summary>Save a password (ADR 0208): save it, or update the saved one.</summary>
    public const ushort PasswordSave = 1;

    /// <summary>Save a password: never for this app. "Not now" is <see cref="Dismissed"/>.</summary>
    public const ushort PasswordNever = 2;

    /// <summary>Install (ADR 0211): "Install" (or "Update"). "Cancel" is <see cref="Dismissed"/>.</summary>
    public const ushort Install = 1;

    /// <summary>Install, when the kept data of the app is of a newer version, and only then: delete the data and install.</summary>
    public const ushort InstallDeletingData = 2;

    /// <summary>Uninstall (ADR 0211): "Uninstall". "Cancel" is <see cref="Dismissed"/>.</summary>
    public const ushort Uninstall = 1;

    /// <summary>The list under a sign-in field: the user name at <paramref name="index"/> of it.</summary>
    public static ushort SignIn(int index) => (ushort)(index + 1);

    /// <summary>Chooser: added to the target's number (from 1) for "Always" (ADR 0187).</summary>
    public const ushort ChooserAlways = 0x8000;
}

/// <summary>What a file picker asks for (Android's Storage Access Framework intents).</summary>
public enum PickerMode : byte
{
    /// <summary>ACTION_OPEN_DOCUMENT: existing files.</summary>
    Open = 1,

    /// <summary>ACTION_CREATE_DOCUMENT: a new file, named by the user.</summary>
    Create = 2,

    /// <summary>ACTION_OPEN_DOCUMENT_TREE: a folder.</summary>
    OpenTree = 3,
}

/// <summary>A document sysd granted after a file picker (PickResult, 0x8024).</summary>
public sealed record PickedDocument(string Uri, string DisplayName, string MimeType, ulong Size);

/// <summary>The answer to RequestDialog with a file picker (0x8024): the granted documents, empty when dismissed.</summary>
public sealed record PickOutcome(ulong ShownUs, IReadOnlyList<PickedDocument> Documents)
{
    public bool Equals(PickOutcome? other) => other is not null && ShownUs == other.ShownUs && Documents.SequenceEqual(other.Documents);

    public override int GetHashCode() => Documents.Count;
}

/// <summary>
/// One app a chooser offers: its label in the requested locale, what the app
/// calls the activity (empty when that is the label) and its icon. Windows'
/// own handler has no package.
/// </summary>
public sealed record ChooserTarget(string Package, string Activity, string Label, string Detail, string IconPngPath);

/// <summary>
/// One Wi-Fi network an app asks to join (ADR 0267): its name, whether it
/// is protected, and 0 to 4 bars, or <see cref="NotHeard"/>.
/// </summary>
public sealed record WifiJoinNetwork(string Name, bool Secured, byte Bars)
{
    public const byte NotHeard = 255;
}

/// <summary>What a system dialog asks.</summary>
public abstract record DialogBody
{
    private DialogBody()
    {
    }

    /// <summary>
    /// A runtime permission request for one permission group (type 1). For the
    /// location group, what Windows can tell about the PC's position (ADR 0136):
    /// when it has none, the dialog says so and offers to choose a location.
    /// </summary>
    public sealed record Permission(string Group, IReadOnlyList<string> Permissions, bool OneTime, WindowsLocation WindowsLocation = WindowsLocation.Unknown) : DialogBody
    {
        public bool Equals(Permission? other) => other is not null &&
            Group == other.Group && OneTime == other.OneTime && WindowsLocation == other.WindowsLocation &&
            Permissions.SequenceEqual(other.Permissions);

        public override int GetHashCode() => Group.GetHashCode(StringComparison.Ordinal);
    }

    /// <summary>
    /// An app process that ended abnormally (type 2), or, with
    /// <paramref name="Closed"/>, one that ended itself at once, which is
    /// not a crash (ADR 0190). <paramref name="Details"/> is for a report
    /// about it: install facts, the whole exception, the native stack.
    /// <paramref name="NotOpened"/>: the app was not started.
    /// </summary>
    public sealed record Crash(uint Pid, uint ExitCode, string Reason, bool Closed = false, string Details = "", bool NotOpened = false) : DialogBody;

    /// <summary>
    /// A file picker for an app (type 3): the MIME types it accepts, the
    /// Windows patterns sysd derived from them (empty: all files), whether
    /// several files may be chosen, the suggested name (create) and the
    /// folder to start in.
    /// </summary>
    public sealed record FilePicker(
        PickerMode Mode,
        IReadOnlyList<string> MimeTypes,
        IReadOnlyList<string> Patterns,
        bool Multiple,
        string SuggestedName,
        string InitialDir) : DialogBody
    {
        public bool Equals(FilePicker? other) => other is not null &&
            (Mode, Multiple, SuggestedName, InitialDir) == (other.Mode, other.Multiple, other.SuggestedName, other.InitialDir) &&
            MimeTypes.SequenceEqual(other.MimeTypes) && Patterns.SequenceEqual(other.Patterns);

        public override int GetHashCode() => SuggestedName.GetHashCode(StringComparison.Ordinal);
    }

    /// <summary>
    /// The question when an app opens one of the PC's cameras while the user
    /// allows an image in place of a camera (type 4, ADR 0175): the camera, or an
    /// image file the user chooses. Cancel is <see cref="DialogChoice.Dismissed"/>.
    /// </summary>
    public sealed record CameraSource(string Camera) : DialogBody;

    /// <summary>
    /// Which app takes what the app opens or shares (type 5, ADR 0187).
    /// Answered with the target's number, from 1; <paramref name="Title"/> is
    /// the app's own title, or empty.
    /// </summary>
    public sealed record Chooser(string Title, IReadOnlyList<ChooserTarget> Targets, bool OfferAlways) : DialogBody
    {
        public bool Equals(Chooser? other) => other is not null &&
            (Title, OfferAlways) == (other.Title, other.OfferAlways) && Targets.SequenceEqual(other.Targets);

        public override int GetHashCode() => Title.GetHashCode(StringComparison.Ordinal);
    }

    /// <summary>
    /// The app's saved sign-ins, under the field the user is in (type 6, ADR
    /// 0208): user names only, at a place on the screen in physical pixels.
    /// Answered with <see cref="DialogChoice.SignIn"/>. It takes neither the
    /// foreground nor the keyboard.
    /// </summary>
    public sealed record SignInOffer(int Left, int Top, uint Width, uint Height, bool RightToLeft, IReadOnlyList<string> Users) : DialogBody
    {
        public bool Equals(SignInOffer? other) => other is not null &&
            (Left, Top, Width, Height, RightToLeft) == (other.Left, other.Top, other.Width, other.Height, other.RightToLeft) &&
            Users.SequenceEqual(other.Users);

        public override int GetHashCode() => Users.Count;

        // User names are in no log.
        public override string ToString() => $"SignInOffer {{ {Width} x {Height} at {Left}, {Top} }}";
    }

    /// <summary>
    /// Which of the user's accounts the app gets (type 11, ADR 0238), each
    /// with the name of the app whose account it is, empty for Google's (ADR
    /// 0245). Answered with the account's number, from 1.
    /// </summary>
    public sealed record Accounts(IReadOnlyList<string> Names, IReadOnlyList<string> Apps) : DialogBody
    {
        public bool Equals(Accounts? other) => other is not null && Names.SequenceEqual(other.Names) && Apps.SequenceEqual(other.Apps);

        public override int GetHashCode() => Names.Count;

        // Addresses are in no log.
        public override string ToString() => $"Accounts {{ {Names.Count} }}";
    }

    /// <summary>
    /// Whether the dialog's app gets access to the user's account
    /// <paramref name="Account"/> of the app named <paramref name="App"/> (type
    /// 13, ADR 0245): what that app gives for it, without its password.
    /// Answered with <see cref="DialogChoice.Allow"/> or <see cref="DialogChoice.Deny"/>.
    /// </summary>
    public sealed record AccountAccess(string Account, string App) : DialogBody
    {
        // The account's name is in no log.
        public override string ToString() => $"AccountAccess {{ {App} }}";
    }

    /// <summary>
    /// Whether the dialog's app may do <paramref name="Action"/> (<see
    /// cref="MediaAction"/>) with <paramref name="Count"/> files of other
    /// apps, the first of which are <paramref name="Names"/> (type 15, ADR
    /// 0255). Answered with <see cref="DialogChoice.Allow"/> or <see
    /// cref="DialogChoice.Deny"/>.
    /// </summary>
    public sealed record MediaRequest(MediaAction Action, uint Count, IReadOnlyList<string> Names) : DialogBody
    {
        public bool Equals(MediaRequest? other) => other is not null && Action == other.Action && Count == other.Count && Names.SequenceEqual(other.Names);

        public override int GetHashCode() => HashCode.Combine(Action, Count);

        // The files' names are in no log.
        public override string ToString() => $"MediaRequest {{ {Action}, {Count} }}";
    }

    /// <summary>
    /// Whether the PC joins one of these Wi-Fi networks for the dialog's app
    /// (type 17, ADR 0267). Answered with the network's number, from 1.
    /// <paramref name="Leaves"/>: the PC is on another network of that adapter
    /// now, and leaves it meanwhile.
    /// </summary>
    public sealed record WifiJoin(IReadOnlyList<WifiJoinNetwork> Networks, bool Leaves) : DialogBody
    {
        public bool Equals(WifiJoin? other) => other is not null && Leaves == other.Leaves && Networks.SequenceEqual(other.Networks);

        public override int GetHashCode() => Networks.Count;

        // The networks' names are in no log.
        public override string ToString() => $"WifiJoin {{ {Networks.Count} }}";
    }

    /// <summary>
    /// Takes a picture for an app that asked the camera app for one (type
    /// 12, ADR 0240), written into <paramref name="Folder"/>;
    /// <paramref name="Image"/>: an image file may be chosen instead.
    /// </summary>
    public sealed record TakePicture(string Folder, bool Image) : DialogBody;

    /// <summary>
    /// Lets the user frame the image they chose in place of a camera (type
    /// 14, ADR 0252): <paramref name="Path"/> is a JPEG of it, and
    /// <paramref name="Width"/> by <paramref name="Height"/> the shape of
    /// what the app gets (0 by 0: the image's own).
    /// </summary>
    public sealed record FrameImage(string Path, uint Width, uint Height) : DialogBody;

    /// <summary>
    /// Whether to save what the user signed in with (type 7, ADR 0208), or,
    /// with <paramref name="Update"/>, to replace the saved password of the
    /// same user name. The password is not here.
    /// </summary>
    public sealed record SavePassword(string User, bool Update) : DialogBody
    {
        public override string ToString() => $"SavePassword {{ Update = {Update} }}";
    }

    /// <summary>
    /// Whether the dialog's app (the requester, a store) may install or
    /// update another app (type 8, ADR 0211): the app to install, its version
    /// and, for an update, the installed version; the permissions it requests,
    /// and of those the ones the installed version does not request.
    /// Answered with <see cref="DialogChoice.Install"/>; closing it is "Cancel".
    /// </summary>
    public sealed record Install(
        string Package,
        string Label,
        string IconPngPath,
        string VersionName,
        ulong VersionCode,
        string InstalledVersionName,
        ulong InstalledVersionCode,
        IReadOnlyList<string> Permissions,
        IReadOnlyList<string> NewPermissions,
        ulong NewerDataVersionCode = 0,
        string NewerDataVersionName = "") : DialogBody
    {
        /// <summary>The kept data is of a newer version: the answer is <see cref="DialogChoice.InstallDeletingData"/> or none.</summary>
        public bool HasNewerData => NewerDataVersionCode != 0;

        /// <summary>An installed version is replaced.</summary>
        public bool IsUpdate => InstalledVersionCode != 0 || InstalledVersionName.Length > 0;

        public bool Equals(Install? other) => other is not null &&
            (Package, Label, IconPngPath, VersionName, VersionCode, InstalledVersionName, InstalledVersionCode) ==
            (other.Package, other.Label, other.IconPngPath, other.VersionName, other.VersionCode, other.InstalledVersionName, other.InstalledVersionCode) &&
            Permissions.SequenceEqual(other.Permissions) && NewPermissions.SequenceEqual(other.NewPermissions) &&
            (NewerDataVersionCode, NewerDataVersionName) == (other.NewerDataVersionCode, other.NewerDataVersionName);

        public override int GetHashCode() => Package.GetHashCode(StringComparison.Ordinal);
    }

    /// <summary>
    /// Whether the dialog's app may install or update several apps together,
    /// all or none (type 16, ADR 0211). Answered as <see cref="Install"/>.
    /// </summary>
    public sealed record InstallSet(IReadOnlyList<Install> Apps) : DialogBody
    {
        public bool Equals(InstallSet? other) => other is not null && Apps.SequenceEqual(other.Apps);

        public override int GetHashCode() => Apps.Count;
    }

    /// <summary>
    /// Whether the dialog's app may uninstall another app (type 9, ADR 0211).
    /// Answered with <see cref="DialogChoice.Uninstall"/>; closing it is "Cancel".
    /// </summary>
    public sealed record Uninstall(string Package, string Label, string IconPngPath) : DialogBody;

    /// <summary>
    /// An install the dialog's app asked for by intent failed (type 10, ADR 0211):
    /// a message whose one answer is <see cref="DialogChoice.Dismissed"/> ("OK").
    /// <see cref="Package"/> is empty when the APK could not be read; <see cref="Status"/>
    /// is PackageInstaller's public STATUS_FAILURE_* code.
    /// </summary>
    public sealed record InstallFailed(string Package, string Label, string IconPngPath, int Status) : DialogBody;

    /// <summary>A type this version does not know; it is answered <see cref="DialogChoice.Dismissed"/>.</summary>
    public sealed record Unknown(ushort Type) : DialogBody;
}

/// <summary>A dialog sysd asks the manager to show, with the app's label (in the requested locale) and icon.</summary>
public sealed record SysdDialog(ulong Id, string Package, string Label, string IconPngPath, DialogBody Body);

/// <summary>One answer to WaitDialog (0x8020): dialogs this process holds that were cancelled, and the next one.</summary>
public sealed record DialogBatch(IReadOnlyList<ulong> Cancelled, SysdDialog? Dialog)
{
    public bool Equals(DialogBatch? other) => other is not null && Dialog == other.Dialog && Cancelled.SequenceEqual(other.Cancelled);

    public override int GetHashCode() => Cancelled.Count;
}

/// <summary>The answer to RequestDialog (0x8023): the choice, and the time from the request until the dialog was on screen.</summary>
public sealed record DialogOutcome(ushort Choice, ulong ShownUs);
