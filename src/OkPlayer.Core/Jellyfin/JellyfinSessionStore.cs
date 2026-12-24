using System.Runtime.InteropServices;
using System.Runtime.Versioning;
using System.Security.Cryptography;
using System.Text.Json;

namespace OkPlayer.Core.Jellyfin;

/// <summary>Keeps one sign-in between starts. No method throws.</summary>
public interface IJellyfinSessionStore
{
    /// <summary>The saved sign-in, or null when there is none that can be read.</summary>
    JellyfinSavedSession? Load();

    bool Save(JellyfinSavedSession session);

    /// <summary>False when a sign-in is still on disk.</summary>
    bool Forget();
}

internal interface IDataProtector
{
    byte[] Protect(byte[] data);

    byte[] Unprotect(byte[] data);
}

/// <summary>A file only this Windows account can decrypt.</summary>
public sealed class JellyfinSessionFile : IJellyfinSessionStore
{
    internal const string FileName = "jellyfin-session.bin";
    private const long MaxBytes = 64 * 1024;

    private readonly string _path;
    private readonly IDataProtector _protector;

    [SupportedOSPlatform("windows")]
    public JellyfinSessionFile(string directory) : this(directory, new WindowsDataProtector()) { }

    internal JellyfinSessionFile(string directory, IDataProtector protector) =>
        (_path, _protector) = (Path.Combine(directory, FileName), protector);

    /// <summary>There is a file. Whether it can be read shows <see cref="Load"/>.</summary>
    public bool Exists => File.Exists(_path);

    public JellyfinSavedSession? Load()
    {
        byte[]? plain = null;
        try
        {
            var file = new FileInfo(_path);
            if (!file.Exists || file.LinkTarget is not null || file.Length > MaxBytes)
                return null;
            plain = _protector.Unprotect(ReadFile());
            var session = JsonSerializer.Deserialize(plain, JellyfinContract.Default.JellyfinSavedSession);
            return session is { IsValid: true } ? session : null;
        }
        catch (Exception e) when (IsStorageFailure(e))
        {
            return null;
        }
        finally
        {
            CryptographicOperations.ZeroMemory(plain);
        }
    }

    /// <summary>A virus scanner may hold the file for a moment. That must not look like being signed out.</summary>
    private byte[] ReadFile()
    {
        for (int attempt = 0; ; attempt++)
        {
            try { return File.ReadAllBytes(_path); }
            catch (Exception e) when (attempt < ViewerFile.Retries && e is IOException or UnauthorizedAccessException)
            {
                Thread.Sleep(30);
            }
        }
    }

    public bool Save(JellyfinSavedSession session)
    {
        if (!session.IsValid)
            return false;
        byte[]? plain = null;
        string staged = $"{_path}.{Guid.NewGuid():N}.tmp";
        try
        {
            plain = JsonSerializer.SerializeToUtf8Bytes(session, JellyfinContract.Default.JellyfinSavedSession);
            Directory.CreateDirectory(Path.GetDirectoryName(_path)!);
            File.WriteAllBytes(staged, _protector.Protect(plain));
            File.Move(staged, _path, overwrite: true);
            return true;
        }
        catch (Exception e) when (IsStorageFailure(e))
        {
            Delete(staged);
            return false;
        }
        finally
        {
            CryptographicOperations.ZeroMemory(plain);
        }
    }

    public bool Forget() => Delete(_path);

    private static bool Delete(string path)
    {
        try
        {
            File.Delete(path); // no error when the file is not there
            return true;
        }
        catch (DirectoryNotFoundException)
        {
            return true;
        }
        catch (Exception e) when (IsStorageFailure(e))
        {
            return false;
        }
    }

    private static bool IsStorageFailure(Exception e) =>
        e is IOException or UnauthorizedAccessException or CryptographicException or JsonException
            or NotSupportedException or System.Security.SecurityException;
}

/// <summary>DPAPI in the scope of the signed-in Windows user, without a window of its own.</summary>
[SupportedOSPlatform("windows")]
internal sealed partial class WindowsDataProtector : IDataProtector
{
    private const uint NoUi = 1;

    [StructLayout(LayoutKind.Sequential)]
    private unsafe struct Blob
    {
        public int Length;
        public byte* Data;
    }

    public unsafe byte[] Protect(byte[] data)
    {
        fixed (byte* bytes = data)
        {
            var input = new Blob { Length = data.Length, Data = bytes };
            return Copy(CryptProtectData(&input, 0, 0, 0, 0, NoUi, out Blob output), output);
        }
    }

    public unsafe byte[] Unprotect(byte[] data)
    {
        fixed (byte* bytes = data)
        {
            var input = new Blob { Length = data.Length, Data = bytes };
            return Copy(CryptUnprotectData(&input, 0, 0, 0, 0, NoUi, out Blob output), output);
        }
    }

    private static unsafe byte[] Copy(bool succeeded, Blob output)
    {
        if (!succeeded)
            throw new CryptographicException(Marshal.GetLastPInvokeError());
        try
        {
            return new ReadOnlySpan<byte>(output.Data, output.Length).ToArray();
        }
        finally
        {
            CryptographicOperations.ZeroMemory(new Span<byte>(output.Data, output.Length));
            LocalFree((nint)output.Data);
        }
    }

    [LibraryImport("crypt32.dll", SetLastError = true)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static unsafe partial bool CryptProtectData(
        Blob* input, nint description, nint entropy, nint reserved, nint prompt, uint flags, out Blob output);

    [LibraryImport("crypt32.dll", SetLastError = true)]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static unsafe partial bool CryptUnprotectData(
        Blob* input, nint description, nint entropy, nint reserved, nint prompt, uint flags, out Blob output);

    [LibraryImport("kernel32.dll")]
    [DefaultDllImportSearchPaths(DllImportSearchPath.System32)]
    private static partial nint LocalFree(nint memory);
}
