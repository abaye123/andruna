namespace Andruna.Manager.Core.Updates;

/// <summary>
/// A code signing certificate updates may be signed with, by the SHA-1
/// thumbprint Windows shows and the SHA-256 of the same certificate; both
/// must match.
/// </summary>
public sealed record PinnedSigner(string Thumbprint, string Sha256);

/// <summary>
/// Where updates come from and who must have signed them (ADR 0193). The
/// product uses <see cref="Product"/> and nothing else; tests pass their own.
/// </summary>
/// <param name="Releases">The release list (GitHub's REST API).</param>
/// <param name="Downloads">Every installer address must start with this.</param>
/// <param name="Signers">The certificates an installer may be signed with.</param>
public sealed record UpdateSource(Uri Releases, string Downloads, IReadOnlyList<PinnedSigner> Signers)
{
    /// <summary>The product name an installer's version resource must carry: the certificate also signs other programs.</summary>
    public const string ProductName = "Andruna";

    /// <summary>
    /// This repository's releases. "latest" would not do: it leaves out
    /// pre-releases. Before the certificate is replaced, a release signed
    /// with the old one has to add the new one here (ADR 0193).
    /// </summary>
    public static UpdateSource Product { get; } = new(
        new Uri("https://api.github.com/repos/abaye123/andruna/releases?per_page=30"),
        "https://github.com/abaye123/andruna/releases/download/",
        [new PinnedSigner(
            "EBAE118B2C6434273890DE749EC457C34FE1A882",
            "3D3F238CCA0B395D800A47A7B88EB525D91220524123FE2E968967EDDB14DB00")]);
}
