using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using Microsoft.Win32.SafeHandles;

namespace Andruna.Manager.Core.Updates;

/// <summary>What Windows says about a file's signature.</summary>
/// <param name="Status">WinVerifyTrust's result.</param>
/// <param name="Thumbprint">The signer certificate's SHA-1 thumbprint, when there is a signer.</param>
/// <param name="Sha256">The SHA-256 of the same certificate.</param>
public sealed record SignatureCheck(uint Status, string? Thumbprint, string? Sha256)
{
    /// <summary>CERT_E_UNTRUSTEDROOT: the signature is right, its certificate comes from no authority Windows knows.</summary>
    public const uint UntrustedRoot = 0x800B0109;

    /// <summary>
    /// The file is unchanged since it was signed. Andruna's certificate is
    /// self-signed, so the untrusted root is the expected answer; every other
    /// status (no signature, changed content, a distrusted certificate) is a
    /// refusal. This says nothing about who signed.
    /// </summary>
    public bool IsIntact => Status is 0 or UntrustedRoot;
}

/// <summary>Checks Authenticode signatures with WinVerifyTrust, without going to the network.</summary>
public static class Authenticode
{
    public static SignatureCheck Check(string path, SafeFileHandle file)
    {
        var action = new Guid("00AAC56B-CD44-11d0-8CC2-00C04FC295EE"); // WINTRUST_ACTION_GENERIC_VERIFY_V2
        var pathPointer = Marshal.StringToHGlobalUni(path);
        var infoPointer = Marshal.AllocHGlobal(Marshal.SizeOf<TrustFile>());
        var held = false;
        try
        {
            file.DangerousAddRef(ref held);
            Marshal.StructureToPtr(new TrustFile { Size = (uint)Marshal.SizeOf<TrustFile>(), Path = pathPointer, File = file.DangerousGetHandle() }, infoPointer, false);
            var data = new TrustData
            {
                Size = (uint)Marshal.SizeOf<TrustData>(),
                UiChoice = 2, // WTD_UI_NONE
                UnionChoice = 1, // WTD_CHOICE_FILE
                File = infoPointer,
                StateAction = 1, // WTD_STATEACTION_VERIFY
                Flags = 0x10 | 0x1000 | 0x2000, // no revocation check, cached URLs only, no MD2 or MD4
            };
            var status = WinVerifyTrust(-1, ref action, ref data);
            try
            {
                using var certificate = Signer(data.State);
                return new SignatureCheck(status, certificate?.Thumbprint, certificate is null ? null : Convert.ToHexString(SHA256.HashData(certificate.RawData)));
            }
            finally
            {
                data.StateAction = 2; // WTD_STATEACTION_CLOSE
                _ = WinVerifyTrust(-1, ref action, ref data);
            }
        }
        finally
        {
            if (held)
            {
                file.DangerousRelease();
            }

            Marshal.FreeHGlobal(infoPointer);
            Marshal.FreeHGlobal(pathPointer);
        }
    }

    private static X509Certificate2? Signer(IntPtr state)
    {
        var provider = state == 0 ? 0 : WTHelperProvDataFromStateData(state);
        var signer = provider == 0 ? 0 : WTHelperGetProvSignerFromChain(provider, 0, false, 0);
        var entry = signer == 0 ? 0 : WTHelperGetProvCertFromChain(signer, 0);

        // CRYPT_PROVIDER_CERT: cbStruct, then the PCCERT_CONTEXT.
        var context = entry == 0 ? 0 : Marshal.ReadIntPtr(entry, IntPtr.Size);
        return context == 0 ? null : new X509Certificate2(context);
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct TrustFile
    {
        public uint Size;
        public IntPtr Path;
        public IntPtr File;
        public IntPtr KnownSubject;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct TrustData
    {
        public uint Size;
        public IntPtr PolicyCallbackData;
        public IntPtr SipClientData;
        public uint UiChoice;
        public uint RevocationChecks;
        public uint UnionChoice;
        public IntPtr File;
        public uint StateAction;
        public IntPtr State;
        public IntPtr UrlReference;
        public uint Flags;
        public uint UiContext;
        public IntPtr SignatureSettings;
    }

    [DllImport("wintrust.dll", ExactSpelling = true)]
    private static extern uint WinVerifyTrust(IntPtr window, ref Guid action, ref TrustData data);

    [DllImport("wintrust.dll", ExactSpelling = true)]
    private static extern IntPtr WTHelperProvDataFromStateData(IntPtr state);

    [DllImport("wintrust.dll", ExactSpelling = true)]
    private static extern IntPtr WTHelperGetProvSignerFromChain(IntPtr provider, uint signer, [MarshalAs(UnmanagedType.Bool)] bool counterSigner, uint counterSignerIndex);

    [DllImport("wintrust.dll", ExactSpelling = true)]
    private static extern IntPtr WTHelperGetProvCertFromChain(IntPtr signer, uint index);
}
