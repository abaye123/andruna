using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using Andruna.Manager.Core.Updates;

namespace Andruna.Manager.Core.Components;

/// <summary>
/// Opens a signed message (PKCS #7 with its content inside, as
/// <c>signtool sign /p7 /p7ce Embedded</c> writes it) with Windows' own code.
/// </summary>
public static class SignedMessage
{
    private const uint Encoding = 0x10001; // X509_ASN_ENCODING | PKCS_7_ASN_ENCODING

    /// <summary>
    /// The content, when its first signature is right and by one of
    /// <paramref name="signers"/>; else null and why.
    /// The pin decides who is trusted, so the certificate needs no authority.
    /// </summary>
    public static byte[]? Open(byte[] message, IReadOnlyList<PinnedSigner> signers, out string? detail)
    {
        var para = new VerifyPara { Size = (uint)Marshal.SizeOf<VerifyPara>(), Encoding = Encoding };
        var content = new byte[message.Length]; // the content is part of the message, so never longer
        var length = (uint)content.Length;
        if (!CryptVerifyMessageSignature(ref para, 0, message, (uint)message.Length, content, ref length, out var context))
        {
            detail = "signature: " + new Win32Exception(Marshal.GetLastPInvokeError()).Message;
            return null;
        }

        try
        {
            using var certificate = new X509Certificate2(context);
            var sha256 = Convert.ToHexString(SHA256.HashData(certificate.RawData));
            if (!signers.Any(s => string.Equals(s.Thumbprint, certificate.Thumbprint, StringComparison.OrdinalIgnoreCase)
                                  && string.Equals(s.Sha256, sha256, StringComparison.OrdinalIgnoreCase)))
            {
                detail = $"signed by {certificate.Thumbprint}";
                return null;
            }
        }
        finally
        {
            CertFreeCertificateContext(context);
        }

        detail = null;
        return content[..(int)length];
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct VerifyPara
    {
        public uint Size;
        public uint Encoding;
        public IntPtr Provider;
        public IntPtr GetSignerCertificate;
        public IntPtr GetArgument;
    }

    [DllImport("crypt32.dll", ExactSpelling = true, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CryptVerifyMessageSignature(
        ref VerifyPara para, uint signer, byte[] message, uint messageLength, [Out] byte[] content, ref uint contentLength, out IntPtr certificate);

    [DllImport("crypt32.dll", ExactSpelling = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CertFreeCertificateContext(IntPtr context);
}
