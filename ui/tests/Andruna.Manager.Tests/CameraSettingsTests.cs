using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Settings;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;

namespace Andruna.Manager.Tests;

/// <summary>The camera setting sysd reads (camera-settings.txt, ADR 0175): off by default, saved at once.</summary>
public sealed class CameraSettingsTests : IDisposable
{
    private readonly string _dir = Path.Combine(Path.GetTempPath(), "andruna-camera-settings-" + Guid.NewGuid().ToString("N"));

    public void Dispose()
    {
        try
        {
            Directory.Delete(_dir, true);
        }
        catch (DirectoryNotFoundException)
        {
        }
    }

    [Theory]
    [InlineData("", false)]
    [InlineData("image_in_place=no\n", false)]
    [InlineData("image_in_place=maybe\n", false)]
    [InlineData("image_in_place=yes\n", true)]
    [InlineData("other=1\r\n image_in_place = yes \r\n", true)]
    [InlineData("image_in_place=yes\nimage_in_place=no\n", false)]
    public void OnlyYesTurnsItOn(string text, bool on) => Assert.Equal(on, CameraSettingsStore.Parse(text));

    [Fact]
    public void OffWithoutAFile_SavedAsSysdReadsIt_OtherLinesKept()
    {
        var store = new CameraSettingsStore(Path.Combine(_dir, "system"));
        Assert.False(store.LoadImageInPlace());
        Directory.CreateDirectory(Path.Combine(_dir, "system"));
        File.WriteAllText(store.SettingsFile, "future=1\nimage_in_place=no\n");
        store.SaveImageInPlace(true);
        Assert.True(store.LoadImageInPlace());
        Assert.Equal("future=1\nimage_in_place=yes\n", File.ReadAllText(store.SettingsFile));
        store.SaveImageInPlace(false);
        Assert.False(store.LoadImageInPlace());
    }

    [Fact]
    public void TheSettingsPage_SwitchesIt()
    {
        var system = Path.Combine(_dir, "system");
        var settings = new SettingsStore(Path.Combine(_dir, "system", "manager.json"));
        var camera = new CameraSettingsStore(system);
        var vm = new SettingsViewModel(
            settings, settings.Load(), AppLanguage.System, new AppIdentity("1.0", "x64"),
            new ServiceConnection(new SysdClient("andruna-tests-none-" + Guid.NewGuid().ToString("N")), new FakeHost(false)),
            new KeyStrings(), new WindowSizeStore(system), camera);
        Assert.False(vm.ImageInPlaceOfCamera);
        vm.ImageInPlaceOfCamera = true;
        Assert.True(camera.LoadImageInPlace());
        Assert.False(vm.HasSaveError);
        vm.ImageInPlaceOfCamera = false;
        Assert.False(camera.LoadImageInPlace());
    }

    [Fact]
    public void AlarmsWakeThePc_OnlyOnceSwitchedOn()
    {
        var system = Path.Combine(_dir, "system");
        var settings = new SettingsStore(Path.Combine(_dir, "system", "manager.json"));
        var alarms = new AlarmSettingsStore(system);
        SettingsViewModel Page() => new(
            settings, settings.Load(), AppLanguage.System, new AppIdentity("1.0", "x64"),
            new ServiceConnection(new SysdClient("andruna-tests-none-" + Guid.NewGuid().ToString("N")), new FakeHost(false)),
            new KeyStrings(), new WindowSizeStore(system), alarms: alarms);
        Assert.False(Page().AlarmsWakePc);
        Assert.False(File.Exists(alarms.SettingsFile));
        Page().AlarmsWakePc = true;
        Assert.Equal("wake=yes\n", File.ReadAllText(alarms.SettingsFile));
        var page = Page();
        Assert.True(page.AlarmsWakePc);
        page.AlarmsWakePc = false;
        Assert.Equal("wake=no\n", File.ReadAllText(alarms.SettingsFile));
        Assert.False(page.HasSaveError);
    }

    [Fact]
    public void AppsHaveVulkan_UntilSwitchedOff()
    {
        var system = Path.Combine(_dir, "system");
        var settings = new SettingsStore(Path.Combine(_dir, "system", "manager.json"));
        var graphics = new GraphicsSettingsStore(system);
        SettingsViewModel Page() => new(
            settings, settings.Load(), AppLanguage.System, new AppIdentity("1.0", "x64"),
            new ServiceConnection(new SysdClient("andruna-tests-none-" + Guid.NewGuid().ToString("N")), new FakeHost(false)),
            new KeyStrings(), new WindowSizeStore(system), graphics: graphics);
        Assert.True(Page().VulkanForApps);
        Assert.False(File.Exists(graphics.SettingsFile));
        Page().VulkanForApps = false;
        Assert.Equal("vulkan=no\n", File.ReadAllText(graphics.SettingsFile));
        var page = Page();
        Assert.False(page.VulkanForApps);
        page.VulkanForApps = true;
        Assert.Equal("vulkan=yes\n", File.ReadAllText(graphics.SettingsFile));
        Assert.False(page.HasSaveError);
        File.WriteAllText(graphics.SettingsFile, "vulkan=maybe\n");
        Assert.True(Page().VulkanForApps);
    }
}
