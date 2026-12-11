namespace Andruna.Manager.Core.Settings;

/// <summary>
/// What the user always opens with an app (ADR 0187): sysd keeps it in
/// <c>%LOCALAPPDATA%\Andruna\system\open-by-default\&lt;package&gt;.txt</c>
/// (crates/andruna-sysd/src/chooser.rs) and reads it at every question, so
/// deleting the file clears it.
/// </summary>
public sealed class OpenByDefaultStore(string systemDir)
{
    public string FileOf(string package) => Path.Combine(systemDir, "open-by-default", package + ".txt");

    public bool HasAny(string package) => File.Exists(FileOf(package));

    /// <summary>The user is asked again for everything that opened with the app.</summary>
    public void Clear(string package)
    {
        var file = FileOf(package);
        if (File.Exists(file))
        {
            File.Delete(file);
        }
    }
}
