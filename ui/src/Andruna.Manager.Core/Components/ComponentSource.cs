using Andruna.Manager.Core.Updates;

namespace Andruna.Manager.Core.Components;

/// <summary>
/// Where extra components come from and who must have signed the list of them
/// (ADR 0286). The product uses <see cref="Product"/> and nothing else; tests
/// pass their own.
/// </summary>
/// <param name="Catalogue">The signed catalogue, or null while no packages are offered: then nothing is contacted.</param>
/// <param name="Signers">The certificates the catalogue may be signed with.</param>
public sealed record ComponentSource(Uri? Catalogue, IReadOnlyList<PinnedSigner> Signers)
{
    /// <summary>
    /// The address of the signed catalogue (<c>https://.../catalogue.json.p7</c>).
    /// Empty: no packages are offered yet. The packages lie beside it.
    /// </summary>
    private const string ProductCatalogue = "";

    public static ComponentSource Product { get; } = new(
        ProductCatalogue.Length == 0 ? null : new Uri(ProductCatalogue), UpdateSource.Product.Signers);

    /// <summary>Tests and Debug builds: plain http to this PC itself is allowed.</summary>
    public bool AllowLoopback { get; init; }

    /// <summary>Only https, whatever the address says.</summary>
    public bool IsAllowed(Uri address) => address.IsAbsoluteUri
        && (address.Scheme == Uri.UriSchemeHttps || (AllowLoopback && address.Scheme == Uri.UriSchemeHttp && address.IsLoopback));

    /// <summary>A package's address: its file name in the catalogue's folder, so the list cannot name another server.</summary>
    public Uri AddressOf(ComponentPackage package) => new(Catalogue!, package.File);
}
