using System.Runtime.InteropServices.WindowsRuntime;
using Andruna.Manager.Core.Dialogs;
using Andruna.Manager.Core.Sysd;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Devices.Enumeration;
using Windows.Media.Capture;
using Windows.Media.Core;
using Windows.Media.MediaProperties;
using Windows.Storage.Streams;
using Windows.System;

namespace Andruna.Manager.Notifications;

/// <summary>
/// The camera window (ADR 0240): takes a picture for an app that asked the
/// camera app for one. It shows what the camera sees, then the picture, and
/// writes it as a JPEG into the folder sysd made for it only when the user
/// says to use it. The camera is on only while the window looks through it.
/// </summary>
internal sealed class TakePictureWindow : Window
{
    private const int Width = 720;
    private const int Height = 600;
    private readonly DialogSession _session;
    private readonly TakePicturePrompt _prompt;
    private readonly MediaPlayerElement _view = new() { AutoPlay = true, Stretch = Stretch.Uniform, AreTransportControlsEnabled = false };
    private readonly Image _picture = new() { Stretch = Stretch.Uniform, Visibility = Visibility.Collapsed };
    private readonly TextBlock _message;
    private readonly HyperlinkButton _settings;
    private readonly Button _take;
    private readonly Button _use;
    private readonly Button _again;
    private readonly Button _switch;
    private readonly Button? _choose;
    private readonly List<string> _cameras = [];
    private int _camera;
    private MediaCapture? _capture;
    private MediaSource? _source;
    private byte[]? _taken;
    private bool _busy;
    private bool _closed;
    private bool _rendered;

    public TakePictureWindow(DialogSession session, TakePicturePrompt prompt)
    {
        _session = session;
        _prompt = prompt;
        Title = prompt.WindowTitle;
        SystemBackdrop = new MicaBackdrop();
        AppWindow.SetIcon(Path.Combine(AppContext.BaseDirectory, "Assets", "Andruna.ico"));
        if (App.IsRightToLeft)
        {
            NativeWindow.SetRightToLeftLayout(this);
        }

        if (AppWindow.Presenter is OverlappedPresenter p)
        {
            p.IsMinimizable = false;
        }

        var root = new Grid
        {
            Padding = new Thickness(16),
            RowSpacing = 12,
            FlowDirection = App.FlowDirection,
            RequestedTheme = DialogTheme.Current,
        };
        root.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        root.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1, GridUnitType.Star) });
        root.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        root.Children.Add(new TextBlock
        {
            Text = prompt.Heading,
            Style = (Style)Application.Current.Resources["SubtitleTextBlockStyle"],
            TextWrapping = TextWrapping.Wrap,
        });

        // What a camera sees is not mirrored with the language.
        var stage = new Grid { FlowDirection = FlowDirection.LeftToRight, CornerRadius = new CornerRadius(8) };
        stage.Children.Add(_view);
        stage.Children.Add(_picture);
        _message = new TextBlock
        {
            Text = prompt.Starting,
            TextWrapping = TextWrapping.Wrap,
            TextAlignment = TextAlignment.Center,
            FlowDirection = App.FlowDirection,
        };
        AutomationLive(_message);
        _settings = new HyperlinkButton { Content = prompt.Settings, HorizontalAlignment = HorizontalAlignment.Center, Visibility = Visibility.Collapsed };
        _settings.Click += async (_, _) =>
        {
            // This window would lie on top of the settings.
            await Launcher.LaunchUriAsync(new Uri("ms-settings:privacy-webcam"));
            Answer(DialogChoice.Dismissed);
        };
        var note = new StackPanel { Spacing = 8, VerticalAlignment = VerticalAlignment.Center, MaxWidth = 460 };
        note.Children.Add(_message);
        note.Children.Add(_settings);
        stage.Children.Add(note);
        Grid.SetRow(stage, 1);
        root.Children.Add(stage);

        var buttons = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8, HorizontalAlignment = HorizontalAlignment.Center };
        _take = Add(prompt.Take, true, () => _ = TakeAsync());
        _use = Add(prompt.Use, true, UsePicture);
        _again = Add(prompt.Again, false, () => _ = StartAsync());
        _switch = Add(prompt.Switch, false, () =>
        {
            _camera = (_camera + 1) % _cameras.Count;
            _ = StartAsync();
        });
        if (prompt.OfferImage)
        {
            _choose = Add(prompt.ChooseImage, false, () => Answer(DialogChoice.PictureChooseImage));
        }

        Add(prompt.Cancel, false, () => Answer(DialogChoice.Dismissed));
        Grid.SetRow(buttons, 2);
        root.Children.Add(buttons);
        var escape = new KeyboardAccelerator { Key = VirtualKey.Escape };
        escape.Invoked += (_, e) =>
        {
            e.Handled = true;
            Answer(DialogChoice.Dismissed);
        };
        root.KeyboardAccelerators.Add(escape);
        Content = root;
        Update(false);

        var scale = NativeWindow.GetScale(this);
        NativeWindow.CenterOverForeground(this, (int)(Width * scale), (int)(Height * scale));
        root.Loaded += (_, _) =>
        {
#if DEBUG
            // A snapshot of the window turns no camera on.
            if (Environment.GetEnvironmentVariable("ANDRUNA_MANAGER_SNAPSHOT_DIALOG") is { Length: > 0 })
            {
                return;
            }
#endif
            _ = StartAsync();
        };
        Closed += (_, _) =>
        {
            _closed = true;
            Stop();
            _session.Finish(DialogChoice.Dismissed);
        };
        CompositionTarget.Rendering += OnRendering;
#if DEBUG
        DebugSnapshot.ScheduleIfRequested(root, "ANDRUNA_MANAGER_SNAPSHOT_DIALOG");
#endif

        Button Add(string text, bool accent, Action click)
        {
            var b = new Button { Content = text, Padding = new Thickness(16, 7, 16, 7) };
            if (accent)
            {
                b.Style = (Style)Application.Current.Resources["AccentButtonStyle"];
            }

            b.Click += (_, _) => click();
            buttons.Children.Add(b);
            return b;
        }
    }

    private static void AutomationLive(TextBlock t) =>
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetLiveSetting(
            t, Microsoft.UI.Xaml.Automation.Peers.AutomationLiveSetting.Polite);

    /// <summary>Shows the buttons that go with what is on screen; <paramref name="live"/>: the camera's view.</summary>
    private void Update(bool live)
    {
        static Visibility When(bool on) => on ? Visibility.Visible : Visibility.Collapsed;
        var taken = _taken is not null;
        _take.Visibility = When(!taken);
        _take.IsEnabled = live;
        _switch.Visibility = When(!taken && _cameras.Count > 1);
        _use.Visibility = _again.Visibility = When(taken);
        if (_choose is not null)
        {
            _choose.Visibility = When(!taken);
        }

        _view.Visibility = When(live);
        _picture.Visibility = When(taken);
    }

    private void Say(string message, bool settings = false)
    {
        _message.Text = message;
        _settings.Visibility = settings ? Visibility.Visible : Visibility.Collapsed;
    }

    private void Stop()
    {
        _view.Source = null;
        _source?.Dispose();
        _source = null;
        _capture?.Dispose();
        _capture = null;
    }

    /// <summary>Turns the chosen camera on and shows what it sees.</summary>
    private async Task StartAsync()
    {
        if (_busy)
        {
            return;
        }

        _busy = true;
        Stop();
        _taken = null;
        _picture.Source = null;
        Say(_prompt.Starting);
        Update(false);
        MediaCapture? capture = null;
        try
        {
            if (_cameras.Count == 0)
            {
                foreach (var d in await DeviceInformation.FindAllAsync(DeviceClass.VideoCapture))
                {
                    _cameras.Add(d.Id);
                }
            }

            if (_cameras.Count == 0)
            {
                Say(_prompt.NoCamera);
                return;
            }

            capture = new MediaCapture();
            await capture.InitializeAsync(new MediaCaptureInitializationSettings
            {
                VideoDeviceId = _cameras[_camera],
                StreamingCaptureMode = StreamingCaptureMode.Video,
            });
            await SetFormatAsync(capture);
            var source = capture.FrameSources.Values
                .Where(s => s.Info.SourceKind == Windows.Media.Capture.Frames.MediaFrameSourceKind.Color)
                .OrderBy(s => s.Info.MediaStreamType == MediaStreamType.VideoPreview ? 0 : 1)
                .FirstOrDefault();
            if (_closed)
            {
                return;
            }

            if (source is null)
            {
                Say(_prompt.Failed);
                return;
            }

            _capture = capture;
            capture = null;
            _capture.Failed += (c, _) => DispatcherQueue.TryEnqueue(() =>
            {
                // Unplugged, or taken by Windows; not one stopped before.
                if (ReferenceEquals(c, _capture) && !_closed)
                {
                    Stop();
                    _cameras.Clear();
                    _camera = 0;
                    Say(_prompt.Failed);
                    Update(false);
                }
            });
            _source = MediaSource.CreateFromMediaFrameSource(source);
            _view.Source = _source;
            Say(string.Empty);
            Update(true);
            _take.Focus(FocusState.Programmatic);
        }
        catch (UnauthorizedAccessException)
        {
            // Windows' own switch: "Let desktop apps access your camera".
            Say(_prompt.NotAllowed, settings: true);
        }
        catch (Exception)
        {
            // In use by another program, unplugged, or a driver's error.
            Say(_prompt.Failed);
        }
        finally
        {
            capture?.Dispose();
            _busy = false;
            if (_closed)
            {
                Stop();
            }
            else if (_capture is null)
            {
                Update(false);
            }
        }
    }

    /// <summary>The most pixels the camera has for a picture.</summary>
    private static async Task SetFormatAsync(MediaCapture capture)
    {
        var same = capture.MediaCaptureSettings.VideoDeviceCharacteristic is
            VideoDeviceCharacteristic.AllStreamsIdentical or VideoDeviceCharacteristic.PreviewPhotoStreamsIdentical;
        var stream = same ? MediaStreamType.VideoPreview : MediaStreamType.Photo;
        var all = capture.VideoDeviceController.GetAvailableMediaStreamProperties(stream);
        var best = TakePicturePrompt.Best(
            all.Select(p => p switch
            {
                VideoEncodingProperties v => new CameraFormat(v.Width, v.Height, v.FrameRate.Denominator == 0 ? 0 : (double)v.FrameRate.Numerator / v.FrameRate.Denominator),
                ImageEncodingProperties i => new CameraFormat(i.Width, i.Height, 0),
                _ => default,
            }).ToArray(),
            live: same);
        if (best >= 0)
        {
            await capture.VideoDeviceController.SetMediaStreamPropertiesAsync(stream, all[best]);
        }
    }

    private async Task TakeAsync()
    {
        if (_busy || _capture is not { } capture)
        {
            return;
        }

        _busy = true;
        _take.IsEnabled = false;
        try
        {
            using var stream = new InMemoryRandomAccessStream();
            await capture.CapturePhotoToStreamAsync(ImageEncodingProperties.CreateJpeg(), stream);
            var taken = new byte[checked((int)stream.Size)];
            stream.Seek(0);
            await stream.ReadAsync(taken.AsBuffer(), (uint)taken.Length, InputStreamOptions.None);
            stream.Seek(0);
            var shown = new BitmapImage();
            await shown.SetSourceAsync(stream);
            if (_closed)
            {
                return;
            }

            Stop();
            _taken = taken;
            _picture.Source = shown;
            Update(false);
            _use.Focus(FocusState.Programmatic);
        }
        catch (Exception)
        {
            if (!_closed)
            {
                Stop();
                Say(_prompt.Failed);
                Update(false);
            }
        }
        finally
        {
            _busy = false;
        }
    }

    private void UsePicture()
    {
        if (_taken is not { } taken)
        {
            return;
        }

        var path = Path.Combine(_prompt.Folder, TakePicturePrompt.FileName);
        try
        {
            File.WriteAllBytes(path, taken);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        {
            _taken = null;
            Say(_prompt.Failed);
            Update(false);
            return;
        }

        NativeWindow.PassForeground();
        _session.FinishPicked(new[] { path });
        Close();
    }

    private void Answer(ushort choice)
    {
        NativeWindow.PassForeground();
        _session.Finish(choice);
        Close();
    }

    private void OnRendering(object? sender, object e)
    {
        if (_rendered)
        {
            return;
        }

        _rendered = true;
        CompositionTarget.Rendering -= OnRendering;
        DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, _session.ReportShown);
    }
}
