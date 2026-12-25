using System.Text.Json;
using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.Updates;

namespace Andruna.Manager.Core.Components;

/// <summary>Why something with a component did not work.</summary>
public enum ComponentFailure
{
    None,

    /// <summary>No connection, or it broke.</summary>
    Network,

    /// <summary>A filter's answer in place of the server's.</summary>
    Blocked,

    /// <summary>The server answered with an error, or does not have the file.</summary>
    Server,

    /// <summary>The list is not signed by Andruna, or its signature is broken.</summary>
    Untrusted,

    /// <summary>The list is signed, but older than one seen before.</summary>
    OlderList,

    /// <summary>The list is signed, but this version cannot read it.</summary>
    UnknownList,

    /// <summary>The file on the server is not the one in the list.</summary>
    Changed,

    /// <summary>The downloaded file is not the one in the list.</summary>
    Corrupt,

    /// <summary>The package's contents are not what the list says.</summary>
    BadPackage,

    NoSpace,

    Disk,

    /// <summary>Another manager of the same user has the folder.</summary>
    InUse,

    /// <summary>What is installed cannot be read from the state file.</summary>
    StateUnreadable,

    /// <summary>sysd does not answer, or refused.</summary>
    Service,

    /// <summary>An app was not installed (the user said no, or sysd refused it, which its dialog told); what was added is removed again.</summary>
    NotInstalled,

    /// <summary>As <see cref="NotInstalled"/>, but something of the component is still installed.</summary>
    HalfInstalled,

    /// <summary>Another component's install did not end; it has to be ended or removed first.</summary>
    OtherUnfinished,

    /// <summary>Some of the component's apps could not be removed.</summary>
    HalfRemoved,
}

/// <summary>The list, or why there is none. Without an address both are empty.</summary>
public sealed record CatalogueResult(ComponentFailure Failure, ComponentCatalogue? Catalogue = null, string? Detail = null);

/// <summary>How an install or a removal ended.</summary>
/// <param name="Failure">Why it did not work.</param>
/// <param name="Left">Apps that are still installed though the operation failed.</param>
/// <param name="Detail">For a developer.</param>
/// <param name="ServiceError">What sysd said, for <see cref="ComponentFailure.Service"/>.</param>
public sealed record ComponentResult(ComponentFailure Failure, IReadOnlyList<string>? Left = null, string? Detail = null, SysdErrorCode? ServiceError = null);

/// <summary>What the components need around them.</summary>
public sealed record ComponentOptions(ComponentSource Source, ComponentFolder Folder, string AndrunaVersion)
{
    /// <summary>The APK files of an installed app.</summary>
    public Func<string, IReadOnlyList<string>> InstalledApks { get; init; } = _ => [];

    /// <summary>Whether data of an app that is not installed was kept (uninstalled with "keep the app's data").</summary>
    public Func<string, bool> HasKeptData { get; init; } = _ => false;

    /// <summary>The free space of the drive a path is on.</summary>
    public Func<string, long> FreeSpace { get; init; } = path => new DriveInfo(Path.GetPathRoot(Path.GetFullPath(path))!).AvailableFreeSpace;
}

/// <summary>How an install dialog ended.</summary>
/// <param name="Outcome">What sysd installed, or null.</param>
/// <param name="IsUnknown">sysd was told to install and its answer did not come: it may still be at it.</param>
public sealed record InstallEnd(InstallOutcome? Outcome, bool IsUnknown = false);

/// <summary>Shows the install dialog for the files of one app, which must be the given one.</summary>
public delegate Task<InstallEnd> InstallApp(IReadOnlyList<string> files, ExpectedApp app);

/// <summary>
/// Extra components (ADR 0286): reads the signed list, downloads and checks a
/// package, and installs its apps through the usual install dialog and sysd.
/// It contacts nothing by itself: each request follows a call from the page.
/// One operation runs at a time; the page sees to that.
/// </summary>
public sealed class ComponentService(ComponentOptions options, UpdateHttp http, ISysdClient sysd, InstallApp install)
{
    private const int MaxCatalogue = 1024 * 1024;

    /// <summary>Free space beyond what is known to be needed (compiled code, the system).</summary>
    public const long Margin = 200L * 1024 * 1024;

    private readonly ComponentFolder _folder = options.Folder;

    /// <summary>What is kept; valid after <see cref="Open"/>.</summary>
    public ComponentState State { get; private set; } = new();

    /// <summary>Takes the folder and reads the state. No network.</summary>
    public ComponentFailure Open()
    {
        if (!_folder.TryOpen())
        {
            return ComponentFailure.InUse;
        }

        try
        {
            State = _folder.Load();
            return ComponentFailure.None;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException or JsonException)
        {
            return ComponentFailure.StateUnreadable;
        }
    }

    /// <summary>Gets the list and checks who signed it. Without an address nothing is contacted and the list is null.</summary>
    public async Task<CatalogueResult> LoadAsync(CancellationToken cancel)
    {
        if (options.Source.Catalogue is not { } address)
        {
            return new CatalogueResult(ComponentFailure.None);
        }

        if (!options.Source.IsAllowed(address))
        {
            return new CatalogueResult(ComponentFailure.Untrusted, Detail: "the address is not https");
        }

        var r = await http.FetchBytesAsync(address, MaxCatalogue, cancel);
        if (r.Bytes is null)
        {
            return new CatalogueResult(Map(r.Failure), Detail: r.Detail);
        }

        if (SignedMessage.Open(r.Bytes, options.Source.Signers, out var detail) is not { } content)
        {
            return new CatalogueResult(ComponentFailure.Untrusted, Detail: detail);
        }

        if (ComponentCatalogue.Parse(content, options.AndrunaVersion) is not { } catalogue)
        {
            return new CatalogueResult(ComponentFailure.UnknownList);
        }

        if (catalogue.Serial < State.Serial)
        {
            return new CatalogueResult(ComponentFailure.OlderList, Detail: $"list {catalogue.Serial}, seen {State.Serial}");
        }

        if (State.Download is { } d && catalogue.Packages.All(p => p.Sha256 != d.Sha256))
        {
            // Part of a file that is not offered any more.
            Discard();
        }

        return catalogue.Serial == State.Serial || TrySave(State with { Serial = catalogue.Serial })
            ? new CatalogueResult(ComponentFailure.None, catalogue)
            : new CatalogueResult(ComponentFailure.Disk);
    }

    /// <summary>The bytes of the package that are here already.</summary>
    public long Downloaded(ComponentPackage p) => State.Download?.Sha256 == p.Sha256 ? _folder.DownloadLength(p.Sha256) : 0;

    /// <summary>
    /// Downloads (continuing what is there), checks, and installs each app in
    /// its dialog. Everything is checked before the first dialog. When an app
    /// is not installed, the apps this install added are removed again.
    /// Cancelling the download keeps what arrived; the dialogs have a Cancel
    /// of their own.
    /// </summary>
    /// <param name="p">A package of the list <see cref="LoadAsync"/> gave.</param>
    /// <param name="progress">Told the bytes there are, from any thread.</param>
    /// <param name="cancel">Stops the download and the check.</param>
    public async Task<ComponentResult> InstallAsync(ComponentPackage p, Action<long> progress, CancellationToken cancel)
    {
        var list = await InstalledAsync(cancel);
        if (!list.IsOk)
        {
            return Service(list);
        }

        var before = list.Value!;

        var record = State.Installed.FirstOrDefault(c => c.Id == p.Id);
        if (record is not null && State.Unfinished?.Id != p.Id && SemVersion.Parse(record.Version)!.CompareTo(SemVersion.Parse(p.Version)) >= 0
            && p.Steps.All(s => before.Contains(s.Package)))
        {
            return new ComponentResult(ComponentFailure.None);
        }

        // Another install that did not end has to be settled first: its record is the only trace of it.
        if (State.Unfinished is { } other && other.Id != p.Id)
        {
            return new ComponentResult(ComponentFailure.OtherUnfinished);
        }

        if (await DownloadAsync(p, progress, cancel) is { Failure: not ComponentFailure.None } failed)
        {
            return failed;
        }

        var files = _folder.FilesPath(p.Sha256);
        _folder.DeleteFiles(p.Sha256);
        try
        {
            var (failure, detail) = await Task.Run(() => ComponentUnpacker.Unpack(_folder.DownloadPath(p.Sha256), p, files, cancel), cancel);
            if (failure != ComponentFailure.None)
            {
                if (failure is ComponentFailure.Corrupt or ComponentFailure.BadPackage)
                {
                    Discard();
                }

                return new ComponentResult(failure, Detail: detail);
            }

            return await InstallAppsAsync(p, record, files, cancel);
        }
        finally
        {
            _folder.DeleteFiles(p.Sha256);
        }
    }

    private async Task<ComponentResult> DownloadAsync(ComponentPackage p, Action<long> progress, CancellationToken cancel)
    {
        if (State.Download is { } old && old.Sha256 != p.Sha256)
        {
            Discard();
        }

        // The package, its files, and sysd's own copy of the apps.
        var needed = p.Size - Downloaded(p) + (2 * p.UnpackedSize) + Margin;
        try
        {
            if (options.FreeSpace(_folder.Path) < needed)
            {
                return new ComponentResult(ComponentFailure.NoSpace);
            }
        }
        catch (IOException e)
        {
            return new ComponentResult(ComponentFailure.Disk, Detail: e.Message);
        }

        var address = options.Source.AddressOf(p);
        if (!options.Source.IsAllowed(address))
        {
            return new ComponentResult(ComponentFailure.Untrusted, Detail: "the address is not https");
        }

        if (State.Download is null)
        {
            // Bytes without a record are of nothing known.
            _folder.DeleteDownload(p.Sha256);
            if (!TrySave(State with { Download = new ComponentDownload(p.Id, p.Sha256, null) }))
            {
                return new ComponentResult(ComponentFailure.Disk);
            }
        }

        var asset = new UpdateAsset(0, p.File, address.AbsoluteUri, p.Size, p.Sha256);
        var r = await http.DownloadAsync(
            asset,
            _folder.DownloadPath(p.Sha256),
            State.Download!.ETag,
            etag => Save(State with { Download = State.Download! with { ETag = etag } }),
            progress,
            cancel);
        return new ComponentResult(Map(r.Failure), Detail: r.Detail);
    }

    private async Task<ComponentResult> InstallAppsAsync(ComponentPackage p, InstalledComponent? record, string files, CancellationToken cancel)
    {
        // Asked now, after the download. An app's version code can be 0, so only this list says what is there.
        var list = await InstalledAsync(cancel);
        if (!list.IsOk)
        {
            return Service(list);
        }

        var there = list.Value!;
        var earlier = (State.Unfinished?.Apps ?? []).Concat(record?.Apps ?? []).ToList();
        bool IsOwn(string package) => there.Contains(package) && earlier.Any(a => a.Added && a.Package == package);

        // What each app is, before any of them is installed.
        var steps = new List<ComponentStep>();
        foreach (var s in p.Steps)
        {
            var r = await sysd.InspectPackageAsync([.. s.Files.Select(f => Path.Combine(files, f))], string.Empty, cancel);
            if (!r.IsOk)
            {
                return Service(r);
            }

            var d = r.Value!;
            if (d.Package != s.Package || !Same(d.SignerSha256, s.Signer) || ComponentRules.IsGoogles(d.Package, d.SignerSha256))
            {
                Discard();
                return new ComponentResult(ComponentFailure.BadPackage, Detail: $"{d.Package} signed by {d.SignerSha256}");
            }

            // This version or a newer one of the same maker is there: nothing to ask.
            if (!there.Contains(s.Package) || d.InstalledVersionCode < d.VersionCode || !await IsInstalledFromAsync(s, cancel))
            {
                steps.Add(s);
            }
        }

        // The package's apps, then those an earlier version or an install that did not end brought.
        List<ComponentApp> apps =
        [
            .. p.Steps.Select(s => s.Package).Concat(earlier.Select(a => a.Package)).Distinct()
                .Select(a => new ComponentApp(a, IsOwn(a))),
        ];
        InstalledComponent Target() => new(p.Id, p.Version, p.Name, [.. apps]);
        var added = new List<(string Package, bool KeepData)>();
        foreach (var s in steps)
        {
            if (!there.Contains(s.Package))
            {
                // Written before its dialog, and for this app alone: one that
                // was never asked about must not count as the component's.
                added.Add((s.Package, options.HasKeptData(s.Package)));
                apps[apps.FindIndex(a => a.Package == s.Package)] = new ComponentApp(s.Package, Added: true);
            }

            if (!TrySave(State with { Unfinished = Target() }))
            {
                var undone = await UninstallAsync(added.SkipLast(there.Contains(s.Package) ? 0 : 1));
                return undone is { Count: 0 } ? new ComponentResult(ComponentFailure.Disk) : new ComponentResult(ComponentFailure.HalfInstalled, undone ?? [.. added.Select(a => a.Package)]);
            }

            var end = await install([.. s.Files.Select(f => Path.Combine(files, f))], new ExpectedApp(s.Package, s.Signer));
            if (end.IsUnknown)
            {
                // sysd may still register it: undoing now could miss it, so the record stays.
                return new ComponentResult(ComponentFailure.HalfInstalled, [.. added.Select(a => a.Package).Append(s.Package).Distinct()]);
            }

            if (end.Outcome?.Package != s.Package)
            {
                return await UndoAsync(added, record);
            }
        }

        var done = State with { Installed = [.. State.Installed.Where(c => c.Id != p.Id), Target()], Unfinished = null, Download = null };
        if (!TrySave(done))
        {
            return new ComponentResult(ComponentFailure.HalfInstalled, [.. apps.Select(a => a.Package)]);
        }

        _folder.DeleteDownload(p.Sha256);
        return new ComponentResult(ComponentFailure.None);
    }

    /// <summary>
    /// Removes what this run added, and nothing else: an app an earlier run
    /// left may be the user's own by now, so it stays recorded and is only
    /// removed after the page asked. Data the user had kept is kept again.
    /// </summary>
    private async Task<ComponentResult> UndoAsync(IReadOnlyList<(string Package, bool KeepData)> added, InstalledComponent? record)
    {
        var left = await UninstallAsync(added);
        if (left is null)
        {
            return new ComponentResult(ComponentFailure.HalfInstalled, [.. added.Select(a => a.Package)]);
        }

        var before = (record?.Apps ?? []).Select(a => a.Package).ToHashSet();
        var gone = added.Select(a => a.Package).Except(left).ToHashSet();
        var open = State.Unfinished!;
        var stay = open.Apps.Where(a => !gone.Contains(a.Package)).ToList();
        var orphans = stay.Where(a => a.Added && !before.Contains(a.Package)).Select(a => a.Package).ToList();
        if (!TrySave(State with { Unfinished = orphans.Count == 0 ? null : open with { Apps = stay } }))
        {
            return new ComponentResult(ComponentFailure.Disk);
        }

        return orphans.Count == 0 ? new ComponentResult(ComponentFailure.NotInstalled) : new ComponentResult(ComponentFailure.HalfInstalled, orphans);
    }

    /// <summary>
    /// The apps <see cref="RemoveAsync"/> would uninstall: those the component
    /// brought and no other component has. Null when it is not installed.
    /// </summary>
    public IReadOnlyList<ComponentApp>? AppsToRemove(string id)
    {
        var parts = new[] { State.Installed.FirstOrDefault(c => c.Id == id), State.Unfinished?.Id == id ? State.Unfinished : null }.OfType<InstalledComponent>().ToList();
        var others = State.Installed.Append(State.Unfinished).OfType<InstalledComponent>().Where(c => c.Id != id).SelectMany(c => c.Apps).Select(a => a.Package).ToHashSet();
        return parts.Count == 0 ? null : [.. parts.SelectMany(c => c.Apps).Where(a => a.Added && !others.Contains(a.Package)).DistinctBy(a => a.Package)];
    }

    /// <summary>Uninstalls the component's apps with their data; the page asked the user before.</summary>
    public async Task<ComponentResult> RemoveAsync(string id)
    {
        if (AppsToRemove(id) is not { } apps)
        {
            return new ComponentResult(ComponentFailure.None);
        }

        var left = await UninstallAsync([.. apps.Select(a => (a.Package, KeepData: false))]);
        if (left is null || left.Count > 0)
        {
            return new ComponentResult(ComponentFailure.HalfRemoved, left ?? [.. apps.Select(a => a.Package)]);
        }

        // An app that stays for another component is that one's to remove from now on.
        var brought = State.Installed.Append(State.Unfinished).OfType<InstalledComponent>().Where(c => c.Id == id)
            .SelectMany(c => c.Apps).Where(a => a.Added).Select(a => a.Package).ToHashSet();
        InstalledComponent TakeOver(InstalledComponent c) => c with { Apps = [.. c.Apps.Select(a => brought.Contains(a.Package) ? a with { Added = true } : a)] };
        return TrySave(State with
        {
            Installed = [.. State.Installed.Where(c => c.Id != id).Select(TakeOver)],
            Unfinished = State.Unfinished?.Id == id ? null : State.Unfinished is { } u ? TakeOver(u) : null,
        })
            ? new ComponentResult(ComponentFailure.None)
            : new ComponentResult(ComponentFailure.Disk);
    }

    /// <summary>Deletes a download that was not used up.</summary>
    public void Discard()
    {
        if (State.Download is { } d)
        {
            _folder.DeleteDownload(d.Sha256);
            _folder.DeleteFiles(d.Sha256);
            TrySave(State with { Download = null });
        }
    }

    /// <summary>The names of the installed apps.</summary>
    public async Task<SysdResult<HashSet<string>>> InstalledAsync(CancellationToken cancel = default)
    {
        var r = await sysd.ListPackageInfoAsync(string.Empty, cancel);
        return r.IsOk
            ? SysdResult<HashSet<string>>.Ok([.. r.Value!.Select(p => p.Package)])
            : r.Cast<HashSet<string>>();
    }

    /// <summary>Uninstalls those that are there; the ones still there afterwards, or null when sysd does not say.</summary>
    private async Task<IReadOnlyList<string>?> UninstallAsync(IEnumerable<(string Package, bool KeepData)> apps)
    {
        if (await InstalledAsync() is not { IsOk: true, Value: { } there })
        {
            return null;
        }

        var left = new List<string>();
        foreach (var app in apps.Where(a => there.Contains(a.Package)).Reverse())
        {
            var r = await sysd.UninstallPackageAsync(app.Package, app.KeepData);
            if (!r.IsOk && r.ErrorCode != SysdErrorCode.NotInstalled)
            {
                left.Add(app.Package);
            }
        }

        return left;
    }

    private async Task<bool> IsInstalledFromAsync(ComponentStep s, CancellationToken cancel)
    {
        var apks = options.InstalledApks(s.Package);
        return apks.Count > 0
            && await sysd.InspectPackageAsync(apks, string.Empty, cancel) is { IsOk: true, Value: { } d }
            && d.Package == s.Package && Same(d.SignerSha256, s.Signer);
    }

    private static bool Same(string a, string b) => string.Equals(a, b, StringComparison.OrdinalIgnoreCase);

    private static ComponentResult Service<T>(SysdResult<T> r) => new(ComponentFailure.Service, Detail: r.Detail, ServiceError: r.ErrorCode);

    private void Save(ComponentState state)
    {
        _folder.Save(state);
        State = state;
    }

    private bool TrySave(ComponentState state)
    {
        try
        {
            Save(state);
            return true;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return false;
        }
    }

    private static ComponentFailure Map(UpdateFailure f) => f switch
    {
        UpdateFailure.None => ComponentFailure.None,
        UpdateFailure.Blocked => ComponentFailure.Blocked,
        UpdateFailure.RateLimited or UpdateFailure.Server => ComponentFailure.Server,
        UpdateFailure.AssetChanged => ComponentFailure.Changed,
        UpdateFailure.NoSpace => ComponentFailure.NoSpace,
        UpdateFailure.Disk => ComponentFailure.Disk,
        UpdateFailure.Corrupt => ComponentFailure.Corrupt,
        _ => ComponentFailure.Network,
    };
}
