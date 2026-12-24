using System.Globalization;
using System.Security.Cryptography;
using System.Text;
using Andruna.Manager.Core.Localization;
using Andruna.Manager.Core.Mvvm;
using Andruna.Manager.Core.Sysd;

namespace Andruna.Manager.Core.ViewModels;

/// <summary>
/// Saving one app's data to an encrypted file, or restoring it (ADR 0263):
/// the check before the user chooses a file, the rules of the password, the
/// progress and cancel, and the text of each end. The password goes to sysd as
/// bytes that are zeroed after the call; it is in no message and no log.
/// </summary>
public sealed class BackupViewModel : ObservableObject
{
    /// <summary>The fewest characters of a new backup's password; sysd asks for the same (MIN_BACKUP_PASSWORD).</summary>
    public const int MinPasswordLength = 10;

    /// <summary>What a password box takes at most: sysd takes 1024 bytes.</summary>
    public const int MaxPasswordLength = 256;

    /// <summary>The extension of a backup file, without the dot.</summary>
    public const string Extension = "andbackup";

    private readonly string _package;
    private readonly string _title;
    private readonly ServiceConnection _service;
    private readonly IStrings _strings;
    private BackupProgress? _progress;
    private ulong? _job;
    private bool _running;
    private bool _cancelling;

    /// <param name="title">The app's name as the user knows it.</param>
    public BackupViewModel(string package, string title, ServiceConnection service, IStrings strings, bool restore)
    {
        _package = package;
        _title = title;
        _service = service;
        _strings = strings;
        IsRestore = restore;
    }

    public bool IsRestore { get; }

    /// <summary>How long one wait for a report lasts at most; other calls of the page go between them.</summary>
    public uint WaitMs { get; init; } = 500;

    /// <summary>The password was wrong: the user can type it again.</summary>
    public bool WasWrongPassword { get; private set; }

    /// <summary>It ended as the user asked; false after an error or a cancel.</summary>
    public bool Succeeded { get; private set; }

    public string ProgressText => _cancelling
        ? _strings.Get("AppBackupCancelling")
        : _progress switch
        {
            { Stage: BackupStage.Copying, Total: > 0 } p => _strings.Format(
                IsRestore ? "AppRestoreCopying" : "AppBackupCopying", PackageList.FormatSize(p.Done), PackageList.FormatSize(p.Total)),
            { Stage: BackupStage.Copying } => _strings.Get("AppBackupPreparing"),
            { Stage: BackupStage.Finishing } => _strings.Get("AppBackupFinishing"),
            _ => _strings.Get("AppBackupPreparing"),
        };

    /// <summary>0 to 1, or null when there is nothing to measure.</summary>
    public double? ProgressFraction => _progress is { Stage: BackupStage.Copying, Total: > 0 } p
        ? Math.Clamp((double)p.Done / p.Total, 0, 1)
        : null;

    public bool CanCancel => _running && !_cancelling && _progress is not { Cancellable: false };

    /// <summary>The file name the dialog suggests: the app's name and the day.</summary>
    public string SuggestedFileName(DateTime now)
    {
        var name = new StringBuilder();
        foreach (var c in _title)
        {
            // Names from apps can have characters that no file name has, and
            // invisible ones that would hide what the name is.
            var bad = Path.GetInvalidFileNameChars().Contains(c) || char.GetUnicodeCategory(c) is UnicodeCategory.Format;
            name.Append(bad ? ' ' : c);
        }

        var title = string.Join(' ', name.ToString().Split(' ', StringSplitOptions.RemoveEmptyEntries)).Trim('.', ' ');
        if (title.Length > 60)
        {
            title = title[..(char.IsHighSurrogate(title[59]) ? 59 : 60)].TrimEnd('.', ' ');
        }

        var day = now.ToString("yyyy-MM-dd", CultureInfo.InvariantCulture);
        return $"{(title.Length == 0 ? _package : title)} {day}.{Extension}";
    }

    /// <summary>What is wrong with a password the user typed, or null.</summary>
    public string? PasswordProblem(string password, string repeated)
    {
        if (IsRestore)
        {
            return password.Length == 0 ? _strings.Get("AppBackupPasswordEmpty") : null;
        }

        if (Normalized(password)?.EnumerateRunes().Count() is not >= MinPasswordLength)
        {
            return _strings.Format("AppBackupPasswordShort", MinPasswordLength);
        }

        return string.Equals(password, repeated, StringComparison.Ordinal) ? null : _strings.Get("AppBackupPasswordDiffers");
    }

    /// <summary>Whether it can be done at all, before the user chooses a file: null, or why not.</summary>
    public async Task<UserMessage?> CheckAsync()
    {
        if (_service.Client is not IBackupClient client)
        {
            return Unavailable();
        }

        var r = await client.CheckBackupAsync(_package);
        return r.IsOk ? null : Failure(r);
    }

    /// <summary>
    /// Saves or restores with the file the user chose; ends with what to tell
    /// the user, or null when the user cancelled it.
    /// </summary>
    public async Task<UserMessage?> RunAsync(string path, string password)
    {
        WasWrongPassword = false;
        Succeeded = false;
        _progress = null;
        _job = null;
        _cancelling = false;
        if (_service.Client is not IBackupClient client)
        {
            return Unavailable();
        }

        _running = true;
        RaiseProgress();
        try
        {
            SysdResult<ulong> begun;
            var secret = Encoding.UTF8.GetBytes(Normalized(password) ?? password);
            try
            {
                begun = IsRestore
                    ? await client.RestoreAppDataAsync(_package, path, secret)
                    : await client.SaveAppDataAsync(_package, path, secret);
            }
            finally
            {
                CryptographicOperations.ZeroMemory(secret);
            }

            if (!begun.IsOk)
            {
                return Failure(begun);
            }

            _job = begun.Value;
            if (_cancelling)
            {
                await SendCancelAsync(client, begun.Value);
            }

            return await FollowAsync(client, begun.Value, path);
        }
        finally
        {
            _running = false;
            RaiseProgress();
        }
    }

    /// <summary>Stops it; <see cref="RunAsync"/> then ends with null. Too late, it ends as usual.</summary>
    public async Task CancelAsync()
    {
        if (!CanCancel || _service.Client is not IBackupClient client)
        {
            return;
        }

        _cancelling = true;
        RaiseProgress();
        if (_job is { } job)
        {
            await SendCancelAsync(client, job);
        }
    }

    private async Task SendCancelAsync(IBackupClient client, ulong job)
    {
        var r = await client.CancelBackupAsync(job);
        if (!r.IsOk || !r.Value)
        {
            _cancelling = false;
            RaiseProgress();
        }
    }

    private async Task<UserMessage?> FollowAsync(IBackupClient client, ulong job, string path)
    {
        uint after = 0;
        while (true)
        {
            var r = await client.WaitBackupAsync(job, after, WaitMs);
            if (!r.IsOk)
            {
                return r.ErrorCode == SysdErrorCode.Cancelled ? null : Failure(r);
            }

            switch (r.Value)
            {
                case SysdResponse.BackupProgressed { Value: var p }:
                    after = p.Sequence;
                    _progress = p;
                    RaiseProgress();
                    break;
                case SysdResponse.AppDataSaved s:
                    Succeeded = true;
                    return Saved(s, path);
                case SysdResponse.AppDataRestored s:
                    Succeeded = true;
                    return Restored(s);
            }
        }
    }

    private UserMessage Saved(SysdResponse.AppDataSaved s, string path)
    {
        var text = _strings.Format("AppBackupDoneMessage", _title, Path.GetFileName(path), PackageList.FormatSize(s.FileSize));
        if (s.LeftOut > 0)
        {
            text += " " + _strings.Format("AppBackupDoneLeftOut", s.LeftOut);
        }

        return new UserMessage(_strings.Get("AppBackupDoneTitle"), text);
    }

    private UserMessage Restored(SysdResponse.AppDataRestored s)
    {
        var text = _strings.Format("AppRestoreDoneMessage", _title);
        text += s.Keys switch
        {
            BackupKeys.None or BackupKeys.Present => string.Empty,
            BackupKeys.Missing => " " + _strings.Get("AppRestoreDoneKeysMissing"),
            _ => " " + _strings.Get("AppRestoreDoneKeysUnknown"),
        };
        return new UserMessage(_strings.Get("AppRestoreDoneTitle"), text);
    }

    private UserMessage Unavailable() => new(FailedTitle, _strings.Get("AppBackupUnavailable"));

    private string FailedTitle => _strings.Get(IsRestore ? "AppRestoreFailedTitle" : "AppBackupFailedTitle");

    private UserMessage Failure<T>(SysdResult<T> r)
    {
        WasWrongPassword = r.ErrorCode == SysdErrorCode.WrongPassword;
        if (r.IsUnsupported)
        {
            return Unavailable();
        }

        var why = r.ErrorCode switch
        {
            // The connection closed while it ran: sysd may have ended it, or
            // may not. "Failed" would be a guess.
            null when _job is not null => _strings.Get(IsRestore ? "AppRestoreLost" : "AppBackupLost"),
            null => ServiceMessages.ForResult(r, _service.Host.IsInstalled, _strings).Message,
            { } code => ServiceMessages.ForError(code, _strings),
        };
        // A restore that sysd ended with an error left the app's data alone,
        // except with this one, whose own text says where the data is.
        if (IsRestore && r.ErrorCode is not (null or SysdErrorCode.AppDataNotSettled))
        {
            why += " " + _strings.Get("AppRestoreNothingChanged");
        }

        return new UserMessage(FailedTitle, why);
    }

    /// <summary>
    /// One form of the password whatever keyboard typed it, so that it opens
    /// the file on another PC; null when it is not valid Unicode text.
    /// </summary>
    private static string? Normalized(string password)
    {
        try
        {
            return password.Normalize(NormalizationForm.FormC);
        }
        catch (ArgumentException)
        {
            return null;
        }
    }

    private void RaiseProgress()
    {
        OnPropertyChanged(nameof(ProgressText));
        OnPropertyChanged(nameof(ProgressFraction));
        OnPropertyChanged(nameof(CanCancel));
    }
}
