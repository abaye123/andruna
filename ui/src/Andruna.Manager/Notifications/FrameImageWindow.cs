using System.Runtime.InteropServices.WindowsRuntime;
using Andruna.Manager.Core.Dialogs;
using Andruna.Manager.Core.Sysd;
using Microsoft.UI;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Windows.Foundation;
using Windows.Storage.Streams;
using Windows.System;

namespace Andruna.Manager.Notifications;

/// <summary>
/// The framing window (ADR 0252): the user zooms, moves and turns the image
/// they chose in place of a camera, for example until a cheque fills the
/// frame. sysd is told only which part of the image the frame shows.
/// </summary>
internal sealed class FrameImageWindow : Window
{
    private const int Width = 760;
    private const int Height = 680;
    private const double KeyStep = 0.05;
    private readonly DialogSession _session;
    private readonly FrameImagePrompt _prompt;
    private readonly Grid _stage = new() { MinHeight = 120, FlowDirection = FlowDirection.LeftToRight };
    private readonly Canvas _frame = new() { IsTabStop = true, UseSystemFocusVisuals = true, HorizontalAlignment = HorizontalAlignment.Center, VerticalAlignment = VerticalAlignment.Center };
    private readonly Image _image = new() { Stretch = Stretch.Fill, RenderTransformOrigin = new Point(0.5, 0.5) };
    private readonly RotateTransform _rotation = new();
    private readonly Slider _zoom;
    private readonly Button _use;
    private readonly Button _turn;
    private ImageFraming? _framing;
    private bool _placing;
    private bool _rendered;

    public FrameImageWindow(DialogSession session, FrameImagePrompt prompt)
    {
        _session = session;
        _prompt = prompt;
        Title = prompt.WindowTitle;
        SystemBackdrop = new MicaBackdrop();
        AppWindow.SetIcon(System.IO.Path.Combine(AppContext.BaseDirectory, "Assets", "Andruna.ico"));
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
        root.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        var text = new StackPanel { Spacing = 4 };
        text.Children.Add(new TextBlock
        {
            Text = prompt.Heading,
            Style = (Style)Application.Current.Resources["SubtitleTextBlockStyle"],
            TextWrapping = TextWrapping.Wrap,
        });
        text.Children.Add(new TextBlock { Text = prompt.Hint, TextWrapping = TextWrapping.Wrap });
        root.Children.Add(text);

        // The frame, black where the image does not reach, as the app gets it.
        _frame.Background = new SolidColorBrush(Colors.Black);
        _frame.ManipulationMode = ManipulationModes.TranslateX | ManipulationModes.TranslateY | ManipulationModes.Scale;
        _frame.ManipulationDelta += OnManipulation;
        _frame.PointerPressed += (_, _) => _frame.Focus(FocusState.Pointer);
        _frame.PointerWheelChanged += OnWheel;
        _frame.KeyDown += OnKey;
        AutomationProperties.SetName(_frame, prompt.ImageName);
        _image.RenderTransform = _rotation;
        _frame.Children.Add(_image);
        _stage.Children.Add(_frame);
        _stage.SizeChanged += (_, _) => Place();
        Grid.SetRow(_stage, 1);
        root.Children.Add(_stage);

        _zoom = new Slider
        {
            Minimum = 1,
            Maximum = ImageFraming.MaxZoom,
            StepFrequency = 0.05,
            SmallChange = 0.1,
            LargeChange = 1,
            Width = 280,
            IsThumbToolTipEnabled = false,
            VerticalAlignment = VerticalAlignment.Center,
        };
        AutomationProperties.SetName(_zoom, prompt.Zoom);
        _zoom.ValueChanged += OnSlider;
        _turn = new Button { Content = prompt.Turn, Padding = new Thickness(16, 7, 16, 7) };
        _turn.Click += (_, _) =>
        {
            _framing?.Turn();
            Place();
        };
        var tools = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 16, HorizontalAlignment = HorizontalAlignment.Center };
        tools.Children.Add(new TextBlock { Text = prompt.Zoom, VerticalAlignment = VerticalAlignment.Center });
        tools.Children.Add(_zoom);
        tools.Children.Add(_turn);
        Grid.SetRow(tools, 2);
        root.Children.Add(tools);

        var buttons = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8, HorizontalAlignment = HorizontalAlignment.Center };
        _use = new Button { Content = prompt.Use, Padding = new Thickness(16, 7, 16, 7), Style = (Style)Application.Current.Resources["AccentButtonStyle"] };
        _use.Click += (_, _) => UseImage();
        var cancel = new Button { Content = prompt.Cancel, Padding = new Thickness(16, 7, 16, 7) };
        cancel.Click += (_, _) => Cancel();
        buttons.Children.Add(_use);
        buttons.Children.Add(cancel);
        Grid.SetRow(buttons, 3);
        root.Children.Add(buttons);
        var escape = new KeyboardAccelerator { Key = VirtualKey.Escape };
        escape.Invoked += (_, e) =>
        {
            e.Handled = true;
            Cancel();
        };
        root.KeyboardAccelerators.Add(escape);
        root.KeyboardAcceleratorPlacementMode = KeyboardAcceleratorPlacementMode.Hidden;
        Content = root;
        _use.IsEnabled = _turn.IsEnabled = _zoom.IsEnabled = false;

        var scale = NativeWindow.GetScale(this);
        NativeWindow.CenterOverForeground(this, (int)(Width * scale), (int)(Height * scale));
        root.Loaded += (_, _) => _ = LoadAsync();
        Closed += (_, _) => _session.Finish(DialogChoice.Dismissed);
        CompositionTarget.Rendering += OnRendering;
#if DEBUG
        DebugSnapshot.ScheduleIfRequested(root, "ANDRUNA_MANAGER_SNAPSHOT_DIALOG");
#endif
    }

    private async Task LoadAsync()
    {
        try
        {
            var bytes = await System.IO.File.ReadAllBytesAsync(_prompt.Path);
            using var stream = new InMemoryRandomAccessStream();
            await stream.WriteAsync(bytes.AsBuffer());
            stream.Seek(0);
            var bitmap = new BitmapImage();
            await bitmap.SetSourceAsync(stream);
            _image.Source = bitmap;
            _framing = new ImageFraming(bitmap.PixelWidth, bitmap.PixelHeight, _prompt.Width, _prompt.Height);
        }
        catch (Exception)
        {
            // sysd made this image a moment ago: it is gone with its dialog.
            Cancel();
            return;
        }

        _use.IsEnabled = _turn.IsEnabled = _zoom.IsEnabled = true;
        Place();
        _use.Focus(FocusState.Programmatic);
    }

    /// <summary>Puts the frame in the stage and the image in the frame.</summary>
    private void Place()
    {
        if (_framing is not { } f || _stage.ActualWidth <= 0 || _stage.ActualHeight <= 0)
        {
            return;
        }

        var width = Math.Min(_stage.ActualWidth, _stage.ActualHeight * f.Shape);
        var height = width / f.Shape;
        _frame.Width = width;
        _frame.Height = height;
        _frame.Clip = new RectangleGeometry { Rect = new Rect(0, 0, width, height) };

        var part = f.Image;
        var (w, h) = (part.Width * width, part.Height * height);
        // The element is laid out unturned about the same centre.
        var (iw, ih) = f.Turns % 2 == 0 ? (w, h) : (h, w);
        _image.Width = iw;
        _image.Height = ih;
        Canvas.SetLeft(_image, (part.Left * width) + ((w - iw) / 2));
        Canvas.SetTop(_image, (part.Top * height) + ((h - ih) / 2));
        _rotation.Angle = f.Turns * 90;
        _placing = true;
        _zoom.Value = f.Zoom;
        _placing = false;
    }

    private void OnSlider(object sender, RangeBaseValueChangedEventArgs e)
    {
        if (!_placing)
        {
            _framing?.ZoomTo(e.NewValue);
            Place();
        }
    }

    private void OnManipulation(object sender, ManipulationDeltaRoutedEventArgs e)
    {
        if (_framing is not { } f)
        {
            return;
        }

        f.Move(e.Delta.Translation.X / _frame.Width, e.Delta.Translation.Y / _frame.Height);
        if (e.Delta.Scale != 1)
        {
            f.ZoomTo(f.Zoom * e.Delta.Scale, e.Position.X / _frame.Width, e.Position.Y / _frame.Height);
        }

        Place();
        e.Handled = true;
    }

    private void OnWheel(object sender, PointerRoutedEventArgs e)
    {
        if (_framing is not { } f)
        {
            return;
        }

        var at = e.GetCurrentPoint(_frame);
        f.ZoomTo(
            f.Zoom * Math.Pow(1.15, at.Properties.MouseWheelDelta / 120.0),
            at.Position.X / _frame.Width,
            at.Position.Y / _frame.Height);
        Place();
        e.Handled = true;
    }

    /// <summary>The arrows look that way: the image moves the other way.</summary>
    private void OnKey(object sender, KeyRoutedEventArgs e)
    {
        if (_framing is not { } f)
        {
            return;
        }

        switch (e.Key)
        {
            case VirtualKey.Left:
                f.Move(KeyStep, 0);
                break;
            case VirtualKey.Right:
                f.Move(-KeyStep, 0);
                break;
            case VirtualKey.Up:
                f.Move(0, KeyStep);
                break;
            case VirtualKey.Down:
                f.Move(0, -KeyStep);
                break;
            case VirtualKey.Add or (VirtualKey)0xBB:
                f.ZoomTo(f.Zoom * 1.15);
                break;
            case VirtualKey.Subtract or (VirtualKey)0xBD:
                f.ZoomTo(f.Zoom / 1.15);
                break;
            default:
                return;
        }

        Place();
        e.Handled = true;
    }

    private void UseImage()
    {
        if (_framing is not { } f)
        {
            return;
        }

        NativeWindow.PassForeground();
        _session.FinishPicked(new[] { f.Answer() });
        Close();
    }

    private void Cancel()
    {
        NativeWindow.PassForeground();
        _session.Finish(DialogChoice.Dismissed);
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
