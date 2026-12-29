namespace Andruna.Manager;

/// <summary>
/// Debug builds only: environment variables that point the manager at a
/// development sysd instance and data tree and at a separate settings file,
/// so screenshots and manual tests never touch the user's real Andruna.
/// Release builds ignore them, unless built with
/// <c>-p:AndrunaDevOverrides=true</c> (measurements of an optimized build
/// against a development sysd; never shipped).
/// <list type="bullet">
/// <item><c>ANDRUNA_MANAGER_INSTANCE</c>: the sysd instance name (as <c>andruna-sysd --instance</c>).</item>
/// <item><c>ANDRUNA_MANAGER_ROOT</c>: the data tree (as <c>andruna-sysd --root</c>).</item>
/// <item><c>ANDRUNA_MANAGER_SETTINGS</c>: the settings file.</item>
/// </list>
/// Everything the manager starts follows them: andruna-launch (Open), sysd
/// when it does not answer and the Start menu shortcuts get <c>--instance</c>
/// and <c>--root</c>; shortcuts go to <c>start-menu</c> in the data tree, as
/// sysd puts them for a <c>--root</c>. The single-instance key and the
/// running mutex include the instance, so a development manager neither
/// hands its command line to the user's manager nor hides it from
/// andruna-launch.
/// </summary>
internal static class DebugOverrides
{
#if DEBUG || ANDRUNA_DEV_OVERRIDES
    public static string? PipeName => Environment.GetEnvironmentVariable("ANDRUNA_MANAGER_INSTANCE") is { Length: > 0 } instance
        ? Core.Sysd.SysdEndpoint.PipeNameForCurrentUser(instance)
        : null;

    public static string? DataRoot => Environment.GetEnvironmentVariable("ANDRUNA_MANAGER_ROOT") is { Length: > 0 } r ? r : null;

    public static string? SettingsPath => Environment.GetEnvironmentVariable("ANDRUNA_MANAGER_SETTINGS") is { Length: > 0 } s ? s : null;

    public static string? Instance => Environment.GetEnvironmentVariable("ANDRUNA_MANAGER_INSTANCE") is { Length: > 0 } i ? i : null;

    /// <summary>
    /// <c>ANDRUNA_MANAGER_NO_SHELL</c>: files the manager saved are not shown
    /// in File Explorer (end-to-end tests, which must not open windows of
    /// the user's shell).
    /// </summary>
    public static bool NoShell => Environment.GetEnvironmentVariable("ANDRUNA_MANAGER_NO_SHELL") == "1";

    /// <summary>
    /// The report worker: ANDRUNA_REPORT_ENDPOINT and ANDRUNA_REPORT_KEY, else
    /// the built-in one; with a data tree of its own (tests, screenshots)
    /// never the built-in one, since the pages ask it by themselves.
    /// </summary>
    public static Core.Diagnostics.ReportEndpointConfig? ReportEndpoint =>
        DataRoot is not null && string.IsNullOrEmpty(Environment.GetEnvironmentVariable(Core.Diagnostics.ReportEndpoint.UrlVariable))
            ? null
            : Core.Diagnostics.ReportEndpoint.Resolve(Environment.GetEnvironmentVariable);
#else
    public static Core.Diagnostics.ReportEndpointConfig? ReportEndpoint => Core.Diagnostics.ReportEndpoint.BuiltIn;

    public static bool NoShell => false;

    public static string? PipeName => null;

    public static string? DataRoot => null;

    public static string? SettingsPath => null;

    public static string? Instance => null;
#endif

#if DEBUG
    /// <summary>
    /// Debug builds only, not measurement builds either: updates come from
    /// <c>ANDRUNA_UPDATE_RELEASES</c> (a release list on the loopback
    /// address), signed by <c>ANDRUNA_UPDATE_SIGNER</c>
    /// (<c>thumbprint:SHA-256</c>); null without them, since a build that is
    /// not installed does not update itself.
    /// </summary>
    public static Core.Updates.UpdateSource? UpdateSource =>
        Uri.TryCreate(Environment.GetEnvironmentVariable("ANDRUNA_UPDATE_RELEASES"), UriKind.Absolute, out var list) && list.IsLoopback
        && Environment.GetEnvironmentVariable("ANDRUNA_UPDATE_SIGNER")?.Split(':') is [var thumbprint, var sha256]
            ? new Core.Updates.UpdateSource(list, list.GetLeftPart(UriPartial.Authority) + "/download/", new[] { new Core.Updates.PinnedSigner(thumbprint, sha256) })
            : null;

    /// <summary>
    /// Debug builds only: the list of extra components comes from
    /// <c>ANDRUNA_COMPONENTS_CATALOGUE</c> (on the loopback address), signed
    /// by <c>ANDRUNA_UPDATE_SIGNER</c>; without them there is no list.
    /// </summary>
    public static Core.Components.ComponentSource ComponentSource =>
        Uri.TryCreate(Environment.GetEnvironmentVariable("ANDRUNA_COMPONENTS_CATALOGUE"), UriKind.Absolute, out var list) && list.IsLoopback
        && Environment.GetEnvironmentVariable("ANDRUNA_UPDATE_SIGNER")?.Split(':') is [var thumbprint, var sha256]
            ? new Core.Components.ComponentSource(list, new[] { new Core.Updates.PinnedSigner(thumbprint, sha256) }) { AllowLoopback = true }
            : new Core.Components.ComponentSource(null, Array.Empty<Core.Updates.PinnedSigner>());
#else
    public static Core.Updates.UpdateSource? UpdateSource => Core.Updates.UpdateSource.Product;

    public static Core.Components.ComponentSource ComponentSource => Core.Components.ComponentSource.Product;
#endif

    /// <summary><c>--instance</c> and <c>--root</c> for what the manager starts, or empty.</summary>
    public static IReadOnlyList<string> InstanceArguments
    {
        get
        {
            var args = new List<string>();
            if (Instance is { } i)
            {
                args.Add("--instance");
                args.Add(i);
            }

            if (DataRoot is { } r)
            {
                args.Add("--root");
                args.Add(r);
            }

            return args;
        }
    }

    /// <summary>Appended to the single-instance key and the running mutex: empty in the product.</summary>
    public static string InstanceSuffix => Instance is { } i ? "." + i : DataRoot is not null ? ".dev" : string.Empty;
}
