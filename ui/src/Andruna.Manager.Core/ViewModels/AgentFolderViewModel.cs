using Andruna.Manager.Core.Diagnostics;
using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Mvvm;

namespace Andruna.Manager.Core.ViewModels;

/// <summary>
/// "Check with an AI agent" (ADR 0280): shows what the folder gets, makes
/// it, and then offers the opening text and the folder. It sends nothing and
/// starts no agent.
/// </summary>
/// <param name="compose">Makes the files in memory; run once, away from the UI thread.</param>
/// <param name="parent">Where the folder goes.</param>
/// <param name="copy">Puts a text on the clipboard.</param>
/// <param name="open">Shows a folder in File Explorer.</param>
public sealed class AgentFolderViewModel(Func<Task<AgentFolder>> compose, string parent, IStrings strings, Action<string> copy, Action<string> open) : ObservableObject
{
    private AgentFolder? _files;
    private string _preview = strings.Get("AgentPreparing");
    private string? _folder;
    private string _problem = string.Empty;
    private string _note = string.Empty;
    private bool _busy;

    /// <summary>Every file with its text, as <see cref="CreateAsync"/> writes them.</summary>
    public string Preview
    {
        get => _preview;
        private set => SetProperty(ref _preview, value);
    }

    /// <summary>The folder, once it is complete.</summary>
    public string? Folder
    {
        get => _folder;
        private set => SetProperty(ref _folder, value);
    }

    /// <summary>What went wrong, or empty.</summary>
    public string Problem
    {
        get => _problem;
        private set => SetProperty(ref _problem, value);
    }

    /// <summary>What the last button did, or empty.</summary>
    public string Note
    {
        get => _note;
        private set => SetProperty(ref _note, value);
    }

    public bool CanCreate => _files is not null && !_busy && Folder is null;

    /// <summary>What the user pastes into the agent: the same for every problem, with nothing from the app in it.</summary>
    public string OpeningText { get; } = AgentFolder.Clean(strings.Get("AgentOpeningText"));

    public Task PrepareAsync() => TryAsync("AgentFailed", async () =>
    {
        try
        {
            _files = await Task.Run(compose);
            Preview = _files.Preview();
        }
        catch
        {
            Preview = string.Empty;
            throw;
        }
    });

    public async Task CreateAsync()
    {
        if (CanCreate)
        {
            var files = _files!;
            await TryAsync("AgentFailed", async () => Folder = await Task.Run(() => files.Create(parent)));
        }
    }

    public Task CopyAsync() => TryAsync("AgentCopyFailed", () =>
    {
        copy(OpeningText);
        Note = strings.Get("AgentCopied");
        return Task.CompletedTask;
    });

    public Task OpenAsync() => TryAsync("AgentOpenFailed", () =>
    {
        if (Folder is { } folder)
        {
            open(folder);
        }

        return Task.CompletedTask;
    });

    /// <summary>Whatever goes wrong is shown with its reason: this runs from event handlers.</summary>
    private async Task TryAsync(string failed, Func<Task> work)
    {
        _busy = true;
        Problem = Note = string.Empty;
        OnPropertyChanged(nameof(CanCreate));
        try
        {
            await work();
        }
        catch (Exception e)
        {
            Problem = strings.Format(failed, e.Message);
        }
        finally
        {
            _busy = false;
            OnPropertyChanged(nameof(CanCreate));
        }
    }
}
