using Andruna.Manager.Core.Diagnostics;
using Andruna.Manager.Localization;
using Microsoft.UI;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Shapes;
using Windows.Foundation;

namespace Andruna.Manager.Pages;

/// <summary>
/// The content of the "hide a part" dialog (ADR 0261): the picture, on which
/// the user draws black rectangles with the mouse, a pen or a finger. The
/// rectangles are erased from the picture when the dialog is confirmed.
/// </summary>
internal sealed class PictureEditor
{
    private readonly Canvas _canvas;
    private readonly double _scale;
    private readonly ReportPictureItem _item;
    private readonly Button _undo;
    private Rectangle? _drawing;
    private Point _from;

    public PictureEditor(ReportPictureItem item, Size window)
    {
        _item = item;
        // What the dialog's title, text, buttons and margins leave of the window.
        _scale = Math.Min(1, Math.Min(Math.Max(200, window.Width - 120) / item.Width, Math.Max(150, window.Height - 330) / item.Height));
        _canvas = new Canvas
        {
            Width = item.Width * _scale,
            Height = item.Height * _scale,
            Background = new ImageBrush { ImageSource = item.Shown, Stretch = Stretch.Fill },
            // The picture is never mirrored.
            FlowDirection = FlowDirection.LeftToRight,
            HorizontalAlignment = HorizontalAlignment.Center,
        };
        _canvas.Clip = new RectangleGeometry { Rect = new Rect(0, 0, _canvas.Width, _canvas.Height) };
        AutomationHelpers.SetId(_canvas, "ReportHidePicture");
        _canvas.PointerPressed += OnPressed;
        _canvas.PointerMoved += OnMoved;
        _canvas.PointerReleased += OnReleased;
        _canvas.PointerCaptureLost += (_, _) => Finish();

        _undo = new Button { Content = Loc.Get("ReportHideUndo"), IsEnabled = false };
        _undo.Click += (_, _) =>
        {
            Rects.RemoveAt(Rects.Count - 1);
            _canvas.Children.RemoveAt(_canvas.Children.Count - 1);
            _undo.IsEnabled = Rects.Count > 0;
        };
        Root = new StackPanel { Spacing = 12 };
        Root.Children.Add(Ui.Paragraph(Loc.Get("ReportHideMessage")));
        Root.Children.Add(_canvas);
        Root.Children.Add(_undo);
#if DEBUG
        if (DebugRect is { } r)
        {
            Begin(new Point(r.X * _scale, r.Y * _scale));
            Extend(new Point((r.X + r.Width) * _scale, (r.Y + r.Height) * _scale));
            Finish();
        }
#endif
    }

#if DEBUG
    /// <summary>A rectangle already drawn, for screenshots.</summary>
    public static PixelRect? DebugRect { get; set; }
#endif

    public StackPanel Root { get; }

    /// <summary>What to erase, in the picture's pixels.</summary>
    public List<PixelRect> Rects { get; } = [];

    private Point _to;

    private void OnPressed(object sender, PointerRoutedEventArgs e)
    {
        if (_drawing is null && _canvas.CapturePointer(e.Pointer))
        {
            Begin(e.GetCurrentPoint(_canvas).Position);
            e.Handled = true;
        }
    }

    private void OnMoved(object sender, PointerRoutedEventArgs e)
    {
        if (_drawing is not null)
        {
            Extend(e.GetCurrentPoint(_canvas).Position);
            e.Handled = true;
        }
    }

    private void OnReleased(object sender, PointerRoutedEventArgs e)
    {
        Finish();
        _canvas.ReleasePointerCapture(e.Pointer);
    }

    private void Begin(Point at)
    {
        (_from, _to) = (at, at);
        _drawing = new Rectangle { Fill = new SolidColorBrush(Colors.Black) };
        _canvas.Children.Add(_drawing);
    }

    private void Extend(Point to)
    {
        _to = to;
        // What is shown is what is erased: whole pixels of the picture.
        if (Covered() is { } r)
        {
            Canvas.SetLeft(_drawing, r.X * _scale);
            Canvas.SetTop(_drawing, r.Y * _scale);
            _drawing!.Width = r.Width * _scale;
            _drawing.Height = r.Height * _scale;
        }
    }

    private void Finish()
    {
        if (_drawing is null)
        {
            return;
        }

        if (Covered() is { } r)
        {
            Rects.Add(r);
        }
        else
        {
            _canvas.Children.Remove(_drawing);
        }

        _drawing = null;
        _undo.IsEnabled = Rects.Count > 0;
    }

    private PixelRect? Covered() => ReportPictures.Covered(_from.X, _from.Y, _to.X, _to.Y, _scale, _item.Width, _item.Height);
}
