using System.Collections.Concurrent;
using System.Diagnostics;
using System.IO.Compression;
using System.Runtime.InteropServices;
using Andruna.Manager.Core.Sysd;
using Andruna.Manager.Core.ViewModels;
using Microsoft.Win32.SafeHandles;

namespace Andruna.Manager.Tests;

/// <summary>
/// The install dialog's progress and cancel (BeginInstall, WaitInstall,
/// CancelInstall): against a scripted sysd for the exact behavior, and against
/// the real andruna-sysd.exe for the production path.
/// </summary>
public class InstallProgressTests
{
    private static readonly KeyStrings Strings = new();

    private static readonly PackageDetails Details = new(
        "com.example.app", 7, "1.2", "Example", 21, 34, string.Concat(Enumerable.Repeat("ab", 32)), 3,
        ["android.permission.INTERNET"], [], string.Empty, 0, string.Empty);

    private static readonly InstallOutcome Installed = new("com.example.app", 7, "1.2", false, CompileStatus.Compiled, string.Empty, 1);

    private static InstallProgress P(uint seq, InstallProgressStage stage, ulong done, ulong total, bool cancellable = true) =>
        new(seq, stage, done, total, cancellable);

    /// <summary>
    /// A sysd that begins install 42 and answers WaitInstall with <paramref name="reports"/>
    /// one by one, then with <paramref name="end"/>; the requests it saw.
    /// </summary>
    private static FakeSysd Scripted(IReadOnlyList<InstallProgress> reports, SysdResponse end, ConcurrentQueue<SysdRequest> seen, Func<SysdRequest, SysdResponse?>? other = null)
    {
        var next = 0;
        return TestServices.PackageSysd([], (id, req) =>
        {
            seen.Enqueue(req);
            if (other?.Invoke(req) is { } answer)
            {
                return TestWire.Encode(answer, id);
            }

            return req.Kind switch
            {
                SysdWire.Kind.InspectPackage => TestWire.Encode(new SysdResponse.Details(Details), id),
                SysdWire.Kind.BeginInstall => TestWire.Encode(new SysdResponse.InstallBegun(42), id),
                SysdWire.Kind.WaitInstall => TestWire.Encode(next < reports.Count ? new SysdResponse.Progress(reports[next++]) : end, id),
                _ => null,
            };
        });
    }

    private static InstallViewModel Vm(FakeSysd sysd, string locale = "en-US") =>
        new(@"C:\Downloads\example.apk", new ServiceConnection(sysd.Client(), new FakeHost(true)), Strings, locale) { WaitMs = 50 };

    [Fact]
    public async Task Install_ShowsEachStep_WithTheFractionSysdReports_AndEndsDone()
    {
        var seen = new ConcurrentQueue<SysdRequest>();
        await using var sysd = Scripted(
            [
                P(1, InstallProgressStage.Copying, 0, 400),
                P(2, InstallProgressStage.Copying, 100, 400),
                P(3, InstallProgressStage.Verifying, 0, 0),
                P(4, InstallProgressStage.ExtractingLibraries, 999, 1000),
                P(5, InstallProgressStage.Compiling, 0, 0),
                P(6, InstallProgressStage.Registering, 0, 0, cancellable: false),
            ],
            new SysdResponse.Installed(Installed),
            seen);
        var vm = Vm(sysd);
        var shown = new List<(string Text, double? Fraction, bool CanCancel)>();
        vm.PropertyChanged += (_, e) =>
        {
            if (e.PropertyName == nameof(InstallViewModel.Progress))
            {
                shown.Add((vm.ProgressText, vm.ProgressFraction, vm.CanCancel));
            }
        };

        await vm.InspectAsync();
        await vm.InstallAsync();

        Assert.Equal(InstallStage.Done, vm.Stage);
        Assert.Equal(
            [
                ("InstallStepPercent:InstallStepCopying|0", 0.0, true),
                ("InstallStepPercent:InstallStepCopying|25", 0.25, true),
                ("InstallStepVerifying", null, true),
                // 99.9 % is not shown as done.
                ("InstallStepPercent:InstallStepLibraries|99", 0.999, true),
                ("InstallStepCompiling", null, true),
                ("InstallStepRegistering", null, false),
            ],
            shown);

        // Each wait asks for the report after the last one seen.
        var waits = seen.Where(r => r.Kind == SysdWire.Kind.WaitInstall).ToList();
        Assert.All(waits, w => Assert.Equal(42ul, w.InstallId));
        Assert.Equal([0u, 1u, 2u, 3u, 4u, 5u, 6u], waits.Select(w => w.Sequence));
        Assert.DoesNotContain(seen, r => r.Kind is SysdWire.Kind.InstallPackage or SysdWire.Kind.CancelInstall);
        Assert.Null(vm.ProgressFraction);
        Assert.Equal(string.Empty, vm.ProgressText);
        Assert.False(vm.CanCancel);
    }

    [Fact]
    public async Task NewerKeptData_IsDeleted_OnlyWithTheAnswerThatSaysSo()
    {
        var seen = new ConcurrentQueue<SysdRequest>();
        await using var sysd = Scripted([], new SysdResponse.Installed(Installed), seen, req => req.Kind switch
        {
            SysdWire.Kind.InspectPackage => new SysdResponse.Details(Details with { NewerDataVersionCode = 9, NewerDataVersionName = "1.4" }),
            SysdWire.Kind.BeginInstallDeletingData => new SysdResponse.InstallBegun(42),
            _ => null,
        });
        var vm = Vm(sysd);
        await vm.InspectAsync();

        Assert.True(vm.DeletesData);
        Assert.Equal("InstallActionDeleteData", vm.ActionText);
        Assert.Equal("InstallNewerDataMessage:\u20661.4\u2069|\u20661.2\u2069", vm.NewerDataText);
        // Nothing goes before the user confirms.
        Assert.DoesNotContain(seen, r => r.Kind == SysdWire.Kind.BeginInstallDeletingData);

        await vm.InstallAsync();
        Assert.Equal(InstallStage.Done, vm.Stage);
        var begun = Assert.Single(seen, r => r.Kind == SysdWire.Kind.BeginInstallDeletingData);
        Assert.Equal(9ul, begun.DataVersionCode);
        Assert.DoesNotContain(seen, r => r.Kind == SysdWire.Kind.BeginInstall);
    }

    [Fact]
    public async Task Cancel_StopsTheInstall_InSysd()
    {
        var cancelled = new TaskCompletionSource();
        var seen = new ConcurrentQueue<SysdRequest>();
        var seq = 0u;
        await using var sysd = TestServices.PackageSysd([], (id, req) =>
        {
            seen.Enqueue(req);
            return req.Kind switch
            {
                SysdWire.Kind.InspectPackage => TestWire.Encode(new SysdResponse.Details(Details), id),
                SysdWire.Kind.BeginInstall => TestWire.Encode(new SysdResponse.InstallBegun(42), id),
                SysdWire.Kind.CancelInstall => Cancel(id),
                SysdWire.Kind.WaitInstall => cancelled.Task.IsCompleted
                    ? TestWire.Encode(new SysdResponse.Error(SysdErrorCode.Cancelled, "the install was cancelled"), id)
                    : TestWire.Encode(new SysdResponse.Progress(P(++seq, InstallProgressStage.Copying, seq, 1000)), id),
                _ => null,
            };
        });
        byte[] Cancel(uint id)
        {
            cancelled.TrySetResult();
            return TestWire.Encode(new SysdResponse.InstallCancelNoted(true), id);
        }

        var vm = Vm(sysd, "he-IL");
        await vm.InspectAsync();
        var install = vm.InstallAsync();
        while (vm.Progress is null)
        {
            await Task.Delay(5);
        }

        Assert.True(vm.CanCancel);
        await vm.CancelAsync();
        Assert.True(vm.IsCancelling || vm.Stage == InstallStage.Cancelled);
        Assert.False(vm.CanCancel);
        await install;

        Assert.Equal(InstallStage.Cancelled, vm.Stage);
        Assert.False(vm.HasProblem);
        Assert.Equal(42ul, Assert.Single(seen, r => r.Kind == SysdWire.Kind.CancelInstall).InstallId);
    }

    [Fact]
    public async Task Cancel_BeforeSysdAnswered_GoesOutWithItsAnswer()
    {
        var seen = new ConcurrentQueue<SysdRequest>();
        var begin = new ManualResetEventSlim();
        var cancelled = 0;
        await using var sysd = TestServices.PackageSysd([], (id, req) =>
        {
            seen.Enqueue(req);
            switch (req.Kind)
            {
                case SysdWire.Kind.InspectPackage:
                    return TestWire.Encode(new SysdResponse.Details(Details), id);
                case SysdWire.Kind.BeginInstall:
                    begin.Wait(TimeSpan.FromSeconds(10));
                    return TestWire.Encode(new SysdResponse.InstallBegun(7), id);
                case SysdWire.Kind.CancelInstall:
                    Interlocked.Exchange(ref cancelled, 1);
                    return TestWire.Encode(new SysdResponse.InstallCancelNoted(true), id);
                case SysdWire.Kind.WaitInstall:
                    return TestWire.Encode(
                        Volatile.Read(ref cancelled) == 1
                            ? new SysdResponse.Error(SysdErrorCode.Cancelled, "cancelled")
                            : new SysdResponse.Progress(P(1, InstallProgressStage.Copying, 0, 10)),
                        id);
                default:
                    return null;
            }
        });

        var vm = Vm(sysd);
        await vm.InspectAsync();
        var install = vm.InstallAsync();
        await vm.CancelAsync();
        Assert.True(vm.IsCancelling);
        Assert.Equal("InstallCancelling", vm.ProgressText);
        begin.Set();
        await install;

        Assert.Equal(InstallStage.Cancelled, vm.Stage);
        var kinds = seen.Select(r => r.Kind).Where(k => k != SysdWire.Kind.InspectPackage && k != SysdWire.Kind.Status).ToList();
        Assert.Equal(SysdWire.Kind.BeginInstall, kinds[0]);
        Assert.Equal(SysdWire.Kind.CancelInstall, kinds[1]);
    }

    [Fact]
    public async Task Cancel_WhenTooLate_SaysSo_AndTheInstallFinishes()
    {
        var seen = new ConcurrentQueue<SysdRequest>();
        await using var sysd = Scripted(
            [
                P(1, InstallProgressStage.Compiling, 0, 0),
                P(1, InstallProgressStage.Compiling, 0, 0),
                P(1, InstallProgressStage.Compiling, 0, 0),
            ],
            new SysdResponse.Installed(Installed),
            seen,
            req => req.Kind == SysdWire.Kind.CancelInstall ? new SysdResponse.InstallCancelNoted(false) : null);
        var vm = Vm(sysd);
        await vm.InspectAsync();
        var install = vm.InstallAsync();
        while (vm.Progress is null && vm.Stage == InstallStage.Installing)
        {
            await Task.Delay(1);
        }

        if (vm.Stage == InstallStage.Installing)
        {
            await vm.CancelAsync();
            if (vm.Stage == InstallStage.Installing)
            {
                Assert.False(vm.IsCancelling);
                Assert.Equal("InstallStepCompiling InstallCancelTooLate", vm.ProgressText);
            }
        }

        await install;
        Assert.Equal(InstallStage.Done, vm.Stage);
    }

    [Fact]
    public async Task OlderSysd_InstallsWithoutSteps_AndCannotCancel()
    {
        var seen = new ConcurrentQueue<SysdRequest>();
        var release = new ManualResetEventSlim();
        await using var sysd = TestServices.PackageSysd([], (id, req) =>
        {
            seen.Enqueue(req);
            switch (req.Kind)
            {
                case SysdWire.Kind.InspectPackage:
                    return TestWire.Encode(new SysdResponse.Details(Details), id);
                case SysdWire.Kind.InstallPackage:
                    release.Wait(TimeSpan.FromSeconds(10));
                    return TestWire.Encode(new SysdResponse.Installed(Installed), id);
                default:
                    // BeginInstall: unknown to this sysd.
                    return null;
            }
        });
        var vm = Vm(sysd);
        await vm.InspectAsync();
        var install = vm.InstallAsync();
        while (!seen.Any(r => r.Kind == SysdWire.Kind.InstallPackage))
        {
            await Task.Delay(5);
        }

        Assert.Equal(InstallStage.Installing, vm.Stage);
        Assert.False(vm.CanCancel);
        Assert.True(vm.IsProgressIndeterminate);
        await vm.CancelAsync();
        release.Set();
        await install;

        Assert.Equal(InstallStage.Done, vm.Stage);
        Assert.DoesNotContain(seen, r => r.Kind == SysdWire.Kind.CancelInstall);
    }

    /// <summary>
    /// Puts the dialog at its confirmation without InspectPackage: the files
    /// here are invalid, which InspectPackage refuses, and the test is about
    /// what the install itself does with them.
    /// </summary>
    private static void Confirm(InstallViewModel vm) =>
        typeof(InstallViewModel).GetProperty(nameof(InstallViewModel.Stage))!.SetValue(vm, InstallStage.Confirm);

    /// <summary>
    /// A zip with an AndroidManifest.xml entry (so sysd copies it as an APK)
    /// and <paramref name="padding"/> bytes of stored data; the manifest is
    /// not a valid one, so sysd copies the file and then refuses it.
    /// </summary>
    private static string InvalidApk(string dir, int padding)
    {
        var path = Path.Combine(dir, "invalid.apk");
        using var zip = ZipFile.Open(path, ZipArchiveMode.Create);
        using (var m = zip.CreateEntry("AndroidManifest.xml", CompressionLevel.NoCompression).Open())
        {
            m.Write([0x03, 0x00, 0x08, 0x00]);
        }

        using (var a = zip.CreateEntry("assets/padding.bin", CompressionLevel.NoCompression).Open())
        {
            var chunk = new byte[1 << 20];
            Random.Shared.NextBytes(chunk);
            for (var left = padding; left > 0; left -= chunk.Length)
            {
                a.Write(chunk, 0, Math.Min(left, chunk.Length));
            }
        }

        return path;
    }

    /// <summary>
    /// A batch oplock on a file (FSCTL_REQUEST_BATCH_OPLOCK): another
    /// process's open of the file for reading breaks it and waits until the
    /// oplock's handle is closed (<see cref="Release"/>). Only for tests: it
    /// stands for a slow source the copy has to wait for.
    /// </summary>
    private sealed class OplockHold : IDisposable
    {
        private const uint GenericRead = 0x80000000;
        private const uint ShareAll = 0x7;
        private const uint OpenExisting = 3;
        private const uint FileFlagOverlapped = 0x40000000;
        private const uint FsctlRequestBatchOplock = 0x00090008;
        private const int ErrorIoPending = 997;

        private readonly SafeFileHandle _file;
        private readonly ManualResetEvent _broken;
        private readonly IntPtr _overlapped;

        private OplockHold(SafeFileHandle file, ManualResetEvent broken, IntPtr overlapped)
        {
            _file = file;
            _broken = broken;
            _overlapped = overlapped;
        }

        public static OplockHold Take(string path)
        {
            // A scanner may still have the new file open, which refuses the
            // oplock for a moment.
            var error = 0;
            for (var attempt = 0; attempt < 50; attempt++)
            {
                var file = CreateFileW(path, GenericRead, ShareAll, IntPtr.Zero, OpenExisting, FileFlagOverlapped, IntPtr.Zero);
                if (file.IsInvalid)
                {
                    throw new IOException($"cannot open {path}: error {Marshal.GetLastWin32Error()}");
                }

                var broken = new ManualResetEvent(false);
                var overlapped = Marshal.AllocHGlobal(Marshal.SizeOf<NativeOverlapped>());
                Marshal.StructureToPtr(new NativeOverlapped { EventHandle = broken.SafeWaitHandle.DangerousGetHandle() }, overlapped, false);
                if (!DeviceIoControl(file, FsctlRequestBatchOplock, IntPtr.Zero, 0, IntPtr.Zero, 0, IntPtr.Zero, overlapped)
                    && (error = Marshal.GetLastWin32Error()) == ErrorIoPending)
                {
                    return new OplockHold(file, broken, overlapped);
                }

                // Not granted (the request completed at once): nothing is pending.
                file.Dispose();
                broken.Dispose();
                Marshal.FreeHGlobal(overlapped);
                Thread.Sleep(100);
            }

            throw new IOException($"no batch oplock on {path}: error {error}");
        }

        /// <summary>Closes the handle: the waiting open goes on.</summary>
        public void Release()
        {
            if (_file.IsClosed)
            {
                return;
            }

            _file.Dispose();
            // Closing completes the request; its OVERLAPPED is freed after that.
            if (_broken.WaitOne(TimeSpan.FromSeconds(10)))
            {
                Marshal.FreeHGlobal(_overlapped);
            }
        }

        public void Dispose()
        {
            Release();
            _broken.Dispose();
        }

        [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        private static extern SafeFileHandle CreateFileW(string name, uint access, uint share, IntPtr security, uint disposition, uint flags, IntPtr template);

        [DllImport("kernel32.dll", SetLastError = true)]
        private static extern bool DeviceIoControl(SafeFileHandle file, uint code, IntPtr input, uint inputSize, IntPtr output, uint outputSize, IntPtr returned, IntPtr overlapped);
    }

    /// <summary>The real sysd on its own instance and data root (under the test's temporary directory).</summary>
    private sealed class RealSysd : IAsyncDisposable
    {
        private readonly Process _process;

        private RealSysd(string exe, string root, string instance)
        {
            Root = root;
            _process = Process.Start(new ProcessStartInfo(exe)
            {
                ArgumentList = { "--instance", instance, "--root", root, "--idle-timeout-ms", "30000" },
                UseShellExecute = false,
                RedirectStandardOutput = true,
                RedirectStandardError = true,
            })!;
            _process.OutputDataReceived += (_, _) => { };
            _process.ErrorDataReceived += (_, _) => { };
            _process.BeginOutputReadLine();
            _process.BeginErrorReadLine();
            Client = new SysdClient(SysdEndpoint.PipeNameForCurrentUser(instance), TimeSpan.FromMilliseconds(200));
            Service = new ServiceConnection(Client, new FakeHost(installed: true, start: () => false), TimeSpan.FromSeconds(5), TimeSpan.FromHours(1));
        }

        public string Root { get; }

        public SysdClient Client { get; }

        public ServiceConnection Service { get; }

        public static async Task<RealSysd?> StartAsync(string name)
        {
            var exe = RealSysdTests.FindSysd();
            if (exe is null)
            {
                return null;
            }

            var root = Path.Combine(Path.GetTempPath(), "andruna-ui-install-" + name + "-" + Guid.NewGuid().ToString("N"));
            Directory.CreateDirectory(root);
            var sysd = new RealSysd(exe, root, $"ui-install-{name}-{Environment.ProcessId}");
            for (var i = 0; i < 50 && (await sysd.Service.CheckAsync()).State != ServiceState.Running; i++)
            {
                await Task.Delay(100);
            }

            return sysd;
        }

        public async ValueTask DisposeAsync()
        {
            Client.Dispose();
            if (!_process.HasExited)
            {
                _process.Kill();
                await _process.WaitForExitAsync();
            }

            _process.Dispose();
            for (var i = 0; i < 20 && Directory.Exists(Root); i++)
            {
                try
                {
                    Directory.Delete(Root, recursive: true);
                }
                catch (IOException)
                {
                    await Task.Delay(100);
                }
            }
        }
    }

    [Fact]
    public async Task RealSysd_ReportsTheSteps_ThenRefusesAnInvalidFile()
    {
        await using var sysd = await RealSysd.StartAsync("refuse");
        if (sysd is null)
        {
            return;
        }

        var apk = InvalidApk(sysd.Root, 48 << 20);
        var vm = new InstallViewModel(apk, sysd.Service, Strings, "en-US") { WaitMs = 50 };
        var reports = new List<InstallProgress>();
        vm.PropertyChanged += (_, e) =>
        {
            if (e.PropertyName == nameof(InstallViewModel.Progress) && vm.Progress is { } p)
            {
                reports.Add(p);
            }
        };

        // InspectAsync refuses the file already; the dialog never offers Install
        // then, but the install path must refuse it the same way.
        await vm.InspectAsync();
        Assert.Equal(InstallStage.Failed, vm.Stage);
        Confirm(vm);
        await vm.InstallAsync();

        Assert.Equal(InstallStage.Failed, vm.Stage);
        Assert.Equal(new UserMessage("InstallFailedTitle", "SysdErrorInvalidPackage"), vm.Problem);
        // The reports came in order and with honest fractions.
        Assert.All(reports, p => Assert.True(p.Total == 0 || p.Done <= p.Total, $"{p}"));
        for (var i = 1; i < reports.Count; i++)
        {
            Assert.True(reports[i - 1].Sequence < reports[i].Sequence);
            Assert.True(reports[i - 1].Stage <= reports[i].Stage);
        }

        Assert.Empty((await sysd.Client.ListPackagesAsync()).Value!);
        Assert.Empty(Directory.EnumerateFileSystemEntries(Path.Combine(sysd.Root, "app")));
    }

    [Fact]
    public async Task RealSysd_CancelLeavesNothingBehind()
    {
        await using var sysd = await RealSysd.StartAsync("cancel");
        if (sysd is null)
        {
            return;
        }

        var apk = InvalidApk(sysd.Root, 64 << 20);
        var vm = new InstallViewModel(apk, sysd.Service, Strings, "he-IL") { WaitMs = 50 };
        Confirm(vm);
        Assert.Equal(ServiceState.Running, (await sysd.Service.CheckAsync()).State);
        var reported = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        vm.PropertyChanged += (_, e) =>
        {
            if (e.PropertyName == nameof(InstallViewModel.Progress) && vm.Progress is not null)
            {
                reported.TrySetResult();
            }
        };

        // The file is held, as a slow disk or a scanning filter holds it:
        // sysd's open for the copy waits until the hold ends. Without it the
        // 64 MiB copy could end, and sysd refuse the file, before the cancel
        // arrived (a race the test lost on a busy PC).
        using var hold = OplockHold.Take(apk);

        // Cancel at once, as a user who clicks Cancel right after Install: the
        // cancel goes out with BeginInstall's answer, while sysd still copies.
        var install = vm.InstallAsync();
        await vm.CancelAsync();
        Assert.True(vm.IsCancelling || vm.Stage == InstallStage.Cancelled);
        // sysd noted the cancel once the dialog's first WaitInstall, which it
        // sends only after the cancel was answered, answered too; or the
        // install ended (a cancel noted before the copy began stops it
        // there, without opening the file). Until then the copy waits.
        await Task.WhenAny(reported.Task, install).WaitAsync(TimeSpan.FromSeconds(30));
        hold.Release();
        await install.WaitAsync(TimeSpan.FromSeconds(60));

        Assert.Equal(InstallStage.Cancelled, vm.Stage);
        Assert.False(vm.HasProblem);
        Assert.Empty((await sysd.Client.ListPackagesAsync()).Value!);
        var app = Path.Combine(sysd.Root, "app");
        Assert.True(!Directory.Exists(app) || !Directory.EnumerateFileSystemEntries(app).Any());
        var data = Path.Combine(sysd.Root, "data");
        Assert.True(!Directory.Exists(data) || !Directory.EnumerateFileSystemEntries(data).Any());
    }
}
