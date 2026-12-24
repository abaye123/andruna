namespace Andruna.Manager.Core.Sysd;

/// <summary>What the saving or restoring of an app's data is doing (crates/andruna-ipc, proto/backup.rs).</summary>
public enum BackupStage : byte
{
    /// <summary>Checking the password and the app, and closing the app.</summary>
    Preparing = 0,

    Copying = 1,

    /// <summary>Putting the result in place: it can no longer be cancelled.</summary>
    Finishing = 2,
}

/// <summary>
/// How far it is (0x8102): <see cref="Done"/> of <see cref="Total"/> bytes
/// while it copies.
/// </summary>
public sealed record BackupProgress(uint Sequence, BackupStage Stage, ulong Done, ulong Total, bool Cancellable);

/// <summary>
/// Whether the security keys the app had when it was saved are on this PC. No
/// backup contains them.
/// </summary>
public enum BackupKeys : byte
{
    /// <summary>The app had none.</summary>
    None = 0,

    Present = 1,

    /// <summary>Some are not: what the app encrypted with them stays unreadable.</summary>
    Missing = 2,

    Unknown = 3,
}

/// <summary>What a request to save or restore an app's data carries; its text says nothing of it.</summary>
public sealed class BackupArguments
{
    /// <summary>The file the user chose.</summary>
    public string Path { get; init; } = string.Empty;

    /// <summary>The password in UTF-8. Its owner zeroes it after the call.</summary>
    public byte[] Password { get; init; } = [];

    public override string ToString() => "BackupArguments";
}

/// <summary>The calls that save an app's data to an encrypted file and restore it (ADR 0263).</summary>
public interface IBackupClient
{
    /// <summary>Whether the app lets its data be saved; the error says why not.</summary>
    Task<SysdResult<bool>> CheckBackupAsync(string package, CancellationToken ct = default);

    /// <summary>Begins to save the app's data to <paramref name="path"/>; the job for <see cref="WaitBackupAsync"/>.</summary>
    Task<SysdResult<ulong>> SaveAppDataAsync(string package, string path, byte[] password, CancellationToken ct = default);

    /// <summary>Begins to put the data in <paramref name="path"/> in the place of the app's present data.</summary>
    Task<SysdResult<ulong>> RestoreAppDataAsync(string package, string path, byte[] password, CancellationToken ct = default);

    /// <summary>
    /// The job's next report after <paramref name="after"/>, or its end:
    /// <see cref="SysdResponse.BackupProgressed"/>, <see cref="SysdResponse.AppDataSaved"/>,
    /// <see cref="SysdResponse.AppDataRestored"/>, or the error it ended with.
    /// </summary>
    Task<SysdResult<SysdResponse>> WaitBackupAsync(ulong job, uint after, uint timeoutMs, CancellationToken ct = default);

    /// <summary>Stops a job; false when it can no longer be stopped.</summary>
    Task<SysdResult<bool>> CancelBackupAsync(ulong job, CancellationToken ct = default);
}
