using System.Diagnostics;
using System.Text;
using Andruna.Manager.Core.Events;

namespace Andruna.Manager.Core.Platform;

/// <summary>Opens Android apps the way Start menu shortcuts do.</summary>
public interface IAppLauncher
{
    /// <summary>Starts <paramref name="package"/> (or one of its activities). Returns false with the reason when andruna-launch could not be run.</summary>
    bool TryOpen(string package, string? activity, out string? error);

    /// <summary>
    /// Passes on the click on a notification of <paramref name="package"/>;
    /// <paramref name="notification"/> is its id, and its tag in hex after a
    /// colon. Returns as <see cref="TryOpen"/>.
    /// </summary>
    bool TryClick(string package, string notification, out string? error);

    /// <summary>Passes on a press on a notification's button, with the text typed for it. Returns as <see cref="TryOpen"/>.</summary>
    bool TryPress(NotificationPress press, out string? error);
}

/// <summary>
/// Runs andruna-launch.exe next to the manager with
/// <c>&lt;package&gt;[/&lt;activity&gt;]</c> (crates/andruna-launch/README.md).
/// andruna-launch shows its own error dialog when sysd refuses.
/// <paramref name="instanceArguments"/> come first: <c>--instance</c> and
/// <c>--root</c> of a development sysd (empty in the product).
/// </summary>
public sealed class LaunchExecutable(string directory, IReadOnlyList<string>? instanceArguments = null) : IAppLauncher
{
    public IReadOnlyList<string> InstanceArguments { get; } = instanceArguments ?? [];

    public const string ExecutableName = "andruna-launch.exe";

    public string ExecutablePath { get; } = Path.Combine(directory, ExecutableName);

    /// <summary>The argument andruna-launch takes for a package and an optional activity.</summary>
    public static string Target(string package, string? activity) =>
        string.IsNullOrEmpty(activity) ? package : $"{package}/{activity}";

    /// <summary>
    /// <paramref name="arguments"/> as one command line (a shortcut's
    /// arguments), each quoted when it has a space or a quote, as
    /// CommandLineToArgvW reads them.
    /// </summary>
    public static string CommandLine(IEnumerable<string> arguments) => string.Join(' ', arguments.Select(Quote));

    private static string Quote(string a)
    {
        if (a.Length > 0 && !a.Any(c => c is ' ' or '\t' or '"'))
        {
            return a;
        }

        var s = new System.Text.StringBuilder("\"");
        var slashes = 0;
        foreach (var c in a)
        {
            if (c == '\\')
            {
                slashes++;
                continue;
            }

            s.Append('\\', c == '"' ? (slashes * 2) + 1 : slashes);
            slashes = 0;
            s.Append(c);
        }

        return s.Append('\\', slashes * 2).Append('"').ToString();
    }

    public bool TryOpen(string package, string? activity, out string? error) =>
        TryRun([Target(package, activity)], out error);

    public bool TryClick(string package, string notification, out string? error) =>
        TryRun(ClickTarget(package, notification), out error);

    /// <summary>The arguments andruna-launch takes for a click on a notification.</summary>
    public static IReadOnlyList<string> ClickTarget(string package, string notification) =>
        ["--notification", notification, package];

    public bool TryPress(NotificationPress press, out string? error) =>
        TryRun(PressTarget(press), out error, press.Text);

    /// <summary>
    /// The arguments andruna-launch takes for a press on a notification's
    /// button. The text goes to its standard input: other programs can read
    /// a command line.
    /// </summary>
    public static IReadOnlyList<string> PressTarget(NotificationPress press) =>
        ["--notification", press.Notification, "--action", press.Action, .. press.Text is null ? Array.Empty<string>() : ["--reply-stdin"], press.Package];

    private bool TryRun(IReadOnlyList<string> target, out string? error, string? input = null)
    {
        if (!File.Exists(ExecutablePath))
        {
            error = $"{ExecutableName} is missing";
            return false;
        }

        try
        {
            var info = new ProcessStartInfo(ExecutablePath) { UseShellExecute = false, WorkingDirectory = Path.GetDirectoryName(ExecutablePath) };
            foreach (var a in InstanceArguments.Concat(target))
            {
                info.ArgumentList.Add(a);
            }

            if (input is not null)
            {
                info.RedirectStandardInput = true;
                info.StandardInputEncoding = new UTF8Encoding(encoderShouldEmitUTF8Identifier: false);
            }

            using var process = Process.Start(info);
            if (input is not null)
            {
                using var text = process?.StandardInput;
                text?.Write(input);
            }

            error = process is null ? "the process did not start" : null;
            return process is not null;
        }
        catch (Exception e) when (e is System.ComponentModel.Win32Exception or InvalidOperationException or IOException)
        {
            error = e.Message;
            return false;
        }
    }
}
