namespace Andruna.Manager.Core.Platform;

/// <summary>
/// What the manager was started (or activated again) for, from its command
/// line:
/// <list type="bullet">
/// <item><c>--page library|google|passwords|components|settings|updates|notices|diagnostics|report|reports</c>: open that page (default: library).</item>
/// <item><c>--app &lt;package&gt;</c>: the page of one installed app.</item>
/// <item><c>--install &lt;file&gt;</c>, or a package file as the only argument (the file association): the install dialog.</item>
/// <item><c>--diagnostics &lt;package&gt;</c>: the diagnostics page for one app (from the crash dialog).</item>
/// <item><c>--report &lt;package&gt; [--capture &lt;id&gt;|protected|none]</c>: the report page for one app (sysd starts this when the user chooses "Report a problem" on an app's window, ADR 0261).</item>
/// <item><c>--background</c>: no window; only the notification bridge (andruna-launch starts this).</item>
/// <item><c>--choose-location &lt;package&gt; [--label &lt;label&gt;]</c>: only the manual location choice for one app (sysd starts this when the user clicks a window's location indicator, ADR 0145).</item>
/// </list>
/// </summary>
public sealed record LaunchRequest(string Page, string? Package = null, string? InstallFile = null, bool Background = false)
{
    /// <summary>The app's page asks at once whether to uninstall the app (Uninstall in the library's menu).</summary>
    public bool AskUninstall { get; init; }

    /// <summary>
    /// From the crash dialog's "Send report" (ADR 0161): the crash to report;
    /// the report page opens with it, for <see cref="Package"/>.
    /// </summary>
    public string? CrashSummary { get; init; }

    /// <summary>The crash's exit code, for a report sent from the app (ADR 0161).</summary>
    public uint CrashExitCode { get; init; }

    /// <summary>What the runtime said about the crash (untranslated), for a report sent from the app.</summary>
    public string? CrashReason { get; init; }

    /// <summary>The app ended itself at once: a report about it, but not of a crash (ADR 0190).</summary>
    public bool CrashClosed { get; init; }

    /// <summary>What sysd knows about the crash beside its reason, for the report.</summary>
    public string? CrashDetails { get; init; }

    /// <summary>The report page opens "Check with an AI agent" at once (ADR 0280), from the crash dialog.</summary>
    public bool Agent { get; init; }

    /// <summary>The picture sysd took of the app's window for a report (<see cref="Diagnostics.ReportCapture"/>), or null when none was asked for.</summary>
    public string? Capture { get; init; }

    /// <summary>The report page starts with an idea instead of a problem.</summary>
    public bool Suggestion { get; init; }

    /// <summary>The app whose location to choose by hand, from a window's location indicator.</summary>
    public string? ChooseLocation { get; init; }

    /// <summary>The app's label, for the location choice.</summary>
    public string? Label { get; init; }

    /// <summary>Package files the manager installs (P-3).</summary>
    public static readonly IReadOnlyList<string> PackageFileTypes = [".apk", ".apks", ".xapk", ".apkm"];

    public static bool IsPackageFile(string path) =>
        PackageFileTypes.Contains(Path.GetExtension(path), StringComparer.OrdinalIgnoreCase);

    /// <summary>
    /// What the install picker and drag and drop take: the package files and
    /// a .zip of split APKs (not a file association: most .zip files are no app).
    /// </summary>
    public static readonly IReadOnlyList<string> InstallableFileTypes = [.. PackageFileTypes, ".zip"];

    public static bool IsInstallableFile(string path) =>
        InstallableFileTypes.Contains(Path.GetExtension(path), StringComparer.OrdinalIgnoreCase);

    /// <summary>Parses the arguments, without the program name.</summary>
    public static LaunchRequest Parse(IReadOnlyList<string> args)
    {
        var request = new LaunchRequest("library");
        for (var i = 0; i < args.Count; i++)
        {
            var next = i + 1 < args.Count ? args[i + 1] : null;
            switch (args[i])
            {
                case "--background":
                    request = request with { Background = true };
                    break;
                case "--page" when next is not null:
                    request = request with { Page = next };
                    i++;
                    break;
                case "--app" when next is not null:
                    request = request with { Page = "app", Package = next };
                    i++;
                    break;
                case "--diagnostics" when next is not null:
                    request = request with { Page = "diagnostics", Package = next };
                    i++;
                    break;
                case "--report" when next is not null:
                    request = request with { Page = "report", Package = next };
                    i++;
                    break;
                case "--capture" when next is not null:
                    request = request with { Capture = next };
                    i++;
                    break;
                case "--choose-location" when next is not null:
                    request = request with { ChooseLocation = next };
                    i++;
                    break;
                case "--label" when next is not null:
                    request = request with { Label = next };
                    i++;
                    break;
                case "--install" when next is not null:
                    request = request with { InstallFile = next };
                    i++;
                    break;
                case var a when !a.StartsWith("--", StringComparison.Ordinal) && IsPackageFile(a):
                    request = request with { InstallFile = a };
                    break;
            }
        }

        return request;
    }

    /// <summary>
    /// Splits a Windows command line (as an activation redirected from a
    /// second instance carries it) into arguments with the rules of
    /// CommandLineToArgvW, and drops the program path when it is the first
    /// argument.
    /// </summary>
    public static IReadOnlyList<string> SplitCommandLine(string commandLine)
    {
        var args = new List<string>();
        var current = new System.Text.StringBuilder();
        var inQuotes = false;
        var any = false;
        for (var i = 0; i < commandLine.Length; i++)
        {
            var c = commandLine[i];
            if (c == '\\')
            {
                var slashes = 0;
                while (i < commandLine.Length && commandLine[i] == '\\')
                {
                    slashes++;
                    i++;
                }

                if (i < commandLine.Length && commandLine[i] == '"')
                {
                    current.Append('\\', slashes / 2);
                    if (slashes % 2 == 1)
                    {
                        current.Append('"');
                    }
                    else
                    {
                        inQuotes = !inQuotes;
                    }
                }
                else
                {
                    current.Append('\\', slashes);
                    i--;
                }

                any = true;
            }
            else if (c == '"')
            {
                inQuotes = !inQuotes;
                any = true;
            }
            else if (char.IsWhiteSpace(c) && !inQuotes)
            {
                if (any)
                {
                    args.Add(current.ToString());
                    current.Clear();
                    any = false;
                }
            }
            else
            {
                current.Append(c);
                any = true;
            }
        }

        if (any)
        {
            args.Add(current.ToString());
        }

        if (args.Count > 0 && args[0].EndsWith(".exe", StringComparison.OrdinalIgnoreCase))
        {
            args.RemoveAt(0);
        }

        return args;
    }
}
