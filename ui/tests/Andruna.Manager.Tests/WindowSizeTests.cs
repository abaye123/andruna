using System.Runtime.CompilerServices;
using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Platform;
using Andruna.Manager.Core.Settings;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>
/// Window sizes (ADR 0109): the global default and "Remember last size per
/// app" in Settings, the per-app choice and "Reset saved size" on the app
/// page, written where sysd reads them (system\window-settings.txt, checked
/// against the golden file crates/andruna-sysd reads in its own tests).
/// </summary>
public sealed class WindowSizeTests : IDisposable
{
    private static readonly KeyStrings Strings = new();
    private readonly string _dir = Path.Combine(Path.GetTempPath(), "andruna-tests-" + Guid.NewGuid().ToString("N"));

    private AndrunaPaths Paths => new(_dir);

    private WindowSizeStore Store => new(Paths.System);

    public void Dispose()
    {
        if (Directory.Exists(_dir))
        {
            Directory.Delete(_dir, recursive: true);
        }
    }

    private static string Golden([CallerFilePath] string here = "") => File.ReadAllText(Path.GetFullPath(Path.Combine(
        Path.GetDirectoryName(here)!, "..", "..", "..", "crates", "andruna-sysd", "tests", "golden", "window-settings.txt"))).Replace("\r\n", "\n");

    private SettingsViewModel Settings()
    {
        var store = new SettingsStore(Path.Combine(_dir, "system", "manager.json"));
        return new SettingsViewModel(store, store.Load(), AppLanguage.System, new AppIdentity("1.0", "x64"),
            new ServiceConnection(new SysdClient("andruna-tests-none-" + Guid.NewGuid().ToString("N")), new FakeHost(false)), Strings, Store);
    }

    private AppPageViewModel AppPage(string package) =>
        new(package, new ServiceConnection(new SysdClient("andruna-tests-none-" + Guid.NewGuid().ToString("N")), new FakeHost(false)), Strings, TestServices.AppPage(Paths));

    private void WriteSaved(string package) => WriteFile(Store.SavedFile(package), "left=10\ntop=20\nwidth=640\nheight=420\n");

    private static void WriteFile(string path, string text)
    {
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        File.WriteAllText(path, text);
    }

    [Fact]
    public void Store_WritesWhatSysdReads_AndReadsItBack()
    {
        var choices = new WindowSizeChoices(WindowSizePreset.TabletLandscape, false, new Dictionary<string, WindowSizePreset>
        {
            ["org.example.notes"] = WindowSizePreset.Large,
            ["com.example.game"] = WindowSizePreset.PhoneLandscape,
        }) { AppTitleBar = false, SwipeBack = SwipeBack.Left, CloseEndsApp = true };

        Store.Save(choices);

        Assert.Equal(Golden(), File.ReadAllText(Store.SettingsFile));
        var back = Store.Load();
        Assert.Equal(choices.Default, back.Default);
        Assert.Equal(choices.Remember, back.Remember);
        Assert.False(back.AppTitleBar);
        Assert.Equal(SwipeBack.Left, back.SwipeBack);
        Assert.True(back.CloseEndsApp);
        Assert.Equal(choices.Apps.OrderBy(a => a.Key), back.Apps.OrderBy(a => a.Key));
        Assert.False(File.Exists(Store.SettingsFile + ".tmp"));
    }

    /// <summary>
    /// The file also holds settings the manager does not edit here (sysd's
    /// <c>window_owner</c>, ADR 0172, and keys of later versions): saving a
    /// window size keeps them, in order, and replaces only its own lines.
    /// </summary>
    [Fact]
    public void Store_KeepsLinesItDoesNotKnow_InOrder()
    {
        WriteFile(Store.SettingsFile,
            "# set by hand\r\nwindow_owner=app\r\ndefault=large\r\nfuture_key=1\r\napp.org.example.old=large\r\nremember=no\r\napp.org.example.gone=phone_portrait\r\nlast=yes\r\n");

        Store.Save(Store.Load() with
        {
            Default = WindowSizePreset.TabletPortrait,
            Apps = new Dictionary<string, WindowSizePreset> { ["org.example.new"] = WindowSizePreset.Large },
        });

        Assert.Equal(
            "# set by hand\nwindow_owner=app\ndefault=tablet_portrait\nfuture_key=1\napp.org.example.new=large\nremember=no\nlast=yes\ntitlebar=app\nswipe_back=off\nclose_ends_app=no\n",
            File.ReadAllText(Store.SettingsFile));

        // A later change keeps them again.
        Store.SetApp("org.example.new", null);
        Assert.Equal(
            "# set by hand\nwindow_owner=app\ndefault=tablet_portrait\nfuture_key=1\nremember=no\nlast=yes\ntitlebar=app\nswipe_back=off\nclose_ends_app=no\n",
            File.ReadAllText(Store.SettingsFile));
    }

    [Fact]
    public void Store_MissingOrDamagedFile_GivesTheDefaults()
    {
        Assert.Equal(WindowSizePreset.PhonePortrait, Store.Load().Default);
        Assert.True(Store.Load().Remember);
        Assert.True(Store.Load().AppTitleBar);
        WriteFile(Store.SettingsFile, "default=huge\nremember=maybe\ntitlebar=purple\nnonsense\napp.x=tiny\n");
        var c = Store.Load();
        Assert.Equal(WindowSizePreset.PhonePortrait, c.Default);
        Assert.True(c.Remember);
        Assert.True(c.AppTitleBar);
        Assert.Empty(c.Apps);
    }

    /// <summary>The touchpad swipe that goes back (ADR 0290): off by default, saved for sysd.</summary>
    [Fact]
    public void Settings_SwipeBack_IsSavedForSysd()
    {
        var vm = Settings();
        Assert.Equal((int)SwipeBack.Off, vm.SwipeBackIndex);

        vm.SwipeBackIndex = (int)SwipeBack.Right;
        Assert.Contains("swipe_back=right\n", File.ReadAllText(Store.SettingsFile));
        Assert.Equal((int)SwipeBack.Right, Settings().SwipeBackIndex);

        // Other choices keep it, and a list without a selection changes nothing.
        vm.RememberWindowSize = false;
        vm.SwipeBackIndex = -1;
        Assert.Equal(SwipeBack.Right, Store.Load().SwipeBack);

        vm.SwipeBackIndex = (int)SwipeBack.Off;
        Assert.Contains("swipe_back=off\n", File.ReadAllText(Store.SettingsFile));
        WriteFile(Store.SettingsFile, "swipe_back=up\n");
        Assert.Equal(SwipeBack.Off, Store.Load().SwipeBack);
    }

    /// <summary>Closing an app's last window ends it (ADR 0291): off by default, saved for sysd.</summary>
    [Fact]
    public void Settings_CloseEndsApp_IsSavedForSysd()
    {
        var vm = Settings();
        Assert.False(vm.CloseEndsApp);
        var changed = new List<string?>();
        vm.PropertyChanged += (_, e) => changed.Add(e.PropertyName);

        vm.CloseEndsApp = true;
        Assert.Contains("close_ends_app=yes\n", File.ReadAllText(Store.SettingsFile));
        Assert.Contains(nameof(SettingsViewModel.CloseEndsApp), changed);
        Assert.True(Settings().CloseEndsApp);

        // Other choices keep it.
        vm.RememberWindowSize = false;
        Store.SetApp("com.example.game", WindowSizePreset.Large);
        Assert.True(Store.Load().CloseEndsApp);

        vm.CloseEndsApp = false;
        Assert.Contains("close_ends_app=no\n", File.ReadAllText(Store.SettingsFile));
        WriteFile(Store.SettingsFile, "close_ends_app=maybe\n");
        Assert.False(Store.Load().CloseEndsApp);
    }

    /// <summary>
    /// "Title bar in the app's color" (ADR 0166): on by default, saved as
    /// <c>titlebar=windows</c> when turned off (sysd applies it to open
    /// windows), and the other choices are kept.
    /// </summary>
    [Fact]
    public void Settings_AppColoredTitleBar_IsSavedForSysd()
    {
        var vm = Settings();
        Assert.True(vm.AppColoredTitleBar);
        var changed = new List<string?>();
        vm.PropertyChanged += (_, e) => changed.Add(e.PropertyName);
        Store.SetApp("com.example.game", WindowSizePreset.Large);

        vm.AppColoredTitleBar = false;

        Assert.Equal("default=phone_portrait\nremember=yes\ntitlebar=windows\nswipe_back=off\nclose_ends_app=no\napp.com.example.game=large\n", File.ReadAllText(Store.SettingsFile));
        Assert.Contains(nameof(SettingsViewModel.AppColoredTitleBar), changed);
        Assert.False(vm.HasSaveError);
        Assert.False(Settings().AppColoredTitleBar);
        Assert.False(Store.Load().AppTitleBar);

        // Other choices keep it.
        vm.RememberWindowSize = false;
        Assert.Contains("titlebar=windows\n", File.ReadAllText(Store.SettingsFile));
        Store.SetApp("com.example.other", WindowSizePreset.PhoneLandscape);
        Assert.False(Store.Load().AppTitleBar);

        vm.AppColoredTitleBar = true;
        Assert.Contains("titlebar=app\n", File.ReadAllText(Store.SettingsFile));
        Assert.True(Settings().AppColoredTitleBar);
    }

    [Fact]
    public void Settings_DefaultSizeAndRemember_AreSavedForSysd()
    {
        var vm = Settings();
        Assert.Equal(0, vm.WindowSizeIndex);
        Assert.True(vm.RememberWindowSize);
        var changed = new List<string?>();
        vm.PropertyChanged += (_, e) => changed.Add(e.PropertyName);

        vm.WindowSizeIndex = 4;
        // An app page chose a size for one app meanwhile: kept.
        Store.SetApp("com.example.game", WindowSizePreset.PhoneLandscape);
        vm.RememberWindowSize = false;

        Assert.Equal("default=large\nremember=no\ntitlebar=app\nswipe_back=off\nclose_ends_app=no\napp.com.example.game=phone_landscape\n", File.ReadAllText(Store.SettingsFile));
        Assert.Contains(nameof(SettingsViewModel.WindowSizeIndex), changed);
        Assert.Contains(nameof(SettingsViewModel.RememberWindowSize), changed);
        Assert.False(vm.HasSaveError);

        // Out of range or unchanged: nothing.
        vm.WindowSizeIndex = 9;
        vm.WindowSizeIndex = -1;
        Assert.Equal(4, vm.WindowSizeIndex);
        Assert.Equal(4, Settings().WindowSizeIndex);
        Assert.False(Settings().RememberWindowSize);
    }

    [Fact]
    public void AppPage_ClearsWhatAlwaysOpensWithTheApp()
    {
        const string App = "com.example.app";
        var store = new OpenByDefaultStore(Paths.System);
        var vm = AppPage(App);
        Assert.Equal((false, "AppDefaultsNone"), (vm.HasDefaults, vm.DefaultsText));

        Directory.CreateDirectory(Path.GetDirectoryName(store.FileOf(App))!);
        File.WriteAllText(store.FileOf(App), "android.intent.action.VIEW geo:\tcom.example.app.Map\n");
        Assert.Equal((true, "AppDefaultsSet"), (vm.HasDefaults, vm.DefaultsText));
        var changed = new List<string?>();
        vm.PropertyChanged += (_, e) => changed.Add(e.PropertyName);
        vm.ClearDefaults();
        Assert.False(File.Exists(store.FileOf(App)));
        Assert.Equal([nameof(AppPageViewModel.HasDefaults), nameof(AppPageViewModel.DefaultsText)], changed);
        vm.ClearDefaults();
    }

    [Fact]
    public void AppPage_PresetAndReset_ForgetTheSavedSize()
    {
        const string App = "com.example.app";
        WriteSaved(App);
        var vm = AppPage(App);
        Assert.Equal(0, vm.WindowSizeIndex);
        Assert.True(vm.HasSavedWindowSize);
        Assert.Equal("AppWindowSizeSaved", vm.SavedWindowSizeText);

        // "Reset saved size".
        vm.ResetWindowSize();
        Assert.False(vm.HasSavedWindowSize);
        Assert.False(File.Exists(Store.SavedFile(App)));
        Assert.Equal("AppWindowSizeNotSaved", vm.SavedWindowSizeText);

        // Another preset: written for sysd, and the saved size is gone.
        WriteSaved(App);
        var changed = new List<string?>();
        vm.PropertyChanged += (_, e) => changed.Add(e.PropertyName);
        vm.WindowSizeIndex = 4; // Tablet, landscape
        Assert.Equal(WindowSizePreset.TabletLandscape, Store.Load().For(App));
        Assert.Contains($"app.{App}=tablet_landscape\n", File.ReadAllText(Store.SettingsFile));
        Assert.False(File.Exists(Store.SavedFile(App)));
        Assert.Contains(nameof(AppPageViewModel.HasSavedWindowSize), changed);
        Assert.Equal(4, AppPage(App).WindowSizeIndex);

        // Back to the default: the app's line is removed; others stay.
        Store.SetApp("org.example.other", WindowSizePreset.Large);
        vm.WindowSizeIndex = 0;
        Assert.Null(Store.Load().For(App));
        Assert.Equal(WindowSizePreset.Large, Store.Load().For("org.example.other"));
        Assert.Equal(0, vm.WindowSizeIndex);
    }
}
