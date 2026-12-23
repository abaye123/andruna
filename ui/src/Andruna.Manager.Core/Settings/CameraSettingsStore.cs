namespace Andruna.Manager.Core.Settings;

/// <summary>
/// The camera settings sysd reads at every camera use
/// (crates/andruna-sysd/src/camera_source.rs, ADR 0175), in
/// <c>%LOCALAPPDATA%\Andruna\system\camera-settings.txt</c>: UTF-8
/// <c>key=value</c> lines. <c>image_in_place=yes</c>: the user may choose an
/// image file in place of a camera; anything else, or no file, is off.
/// </summary>
public sealed class CameraSettingsStore(string systemDir)
{
    private const string Key = "image_in_place";

    public string SettingsFile => Path.Combine(systemDir, "camera-settings.txt");

    /// <summary>Whether an image may be chosen in place of a camera (off when the file is missing or unreadable).</summary>
    public bool LoadImageInPlace()
    {
        try
        {
            return Parse(File.ReadAllText(SettingsFile));
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            return false;
        }
    }

    /// <summary>Saves the choice, keeping lines this version does not know.</summary>
    public void SaveImageInPlace(bool on) => KeyValueFile.Save(SettingsFile, Key, on);

    /// <summary>The last <c>image_in_place</c> line decides; only <c>yes</c> is on.</summary>
    public static bool Parse(string text) => KeyValueFile.IsYes(text, Key);
}
