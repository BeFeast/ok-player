using System;
using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading;
using Microsoft.Win32.SafeHandles;
using OkPlayer.Core;

namespace OkPlayer.App.Services;

/// <summary>The Recycle Bin of Windows, through the shell's IFileOperation.
/// <para>What keeps a file from being deleted for good: right before the shell deletes it, it calls
/// <see cref="Sink.PreDeleteItem"/>, and the answer E_ABORT leaves the file where it is. The flag
/// TSF_DELETE_RECYCLE_IF_POSSIBLE is missing there for a drive without a Recycle Bin and for a bin that is off, but it is
/// set for a file that is too big for the bin. So the file is looked at once more in that call
/// (<see cref="HistoryTrash.MayStillGo"/>): too big, no known limit, another file, or no answer all abort.</para>
/// <para>FOF_WANTNUKEWARNING is behind that: should Windows still want to delete the file, it asks first. And only the
/// place in the bin that Windows names in <see cref="Sink.PostDeleteItem"/> counts as moved.</para></summary>
/// <param name="log">Told why the shell failed.</param>
internal sealed class RecycleBin(Action<Exception> log) : IRecycleBin
{
    public TrashFacts Look(string path) => Look(path, out _);

    /// <param name="place">Where the file really is, as the shell reads it; its folder may be reached through a link, a
    /// mounted volume or a drive made by subst. Null when there is no file, or none that Windows can name.</param>
    private static TrashFacts Look(string path, out string? place)
    {
        place = null;
        if (TrashPath.ProblemOf(path) is not null)
            return new TrashFacts(IsUnclear: true);
        if (NetworkPath.IsNetwork(path))
            return new TrashFacts(Drive: DriveType.Network); // may hang, and is refused anyway
        using SafeFileHandle handle = Open(path, out TrashFacts? refused, out bool denied, out bool inUse);
        if (refused is not null)
            return refused;
        if (!GetFileInformationByHandle(handle, out BY_HANDLE_FILE_INFORMATION info))
            return new TrashFacts(IsUnclear: true);
        if ((info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0)
            return new TrashFacts(Exists: false); // a folder has taken the place of the file
        FileIdentity? file = IdentityOf(handle, info);
        bool unclear = file is null, link = false;
        if ((info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0)
        {
            if (GetFileInformationByHandleEx(handle, FileAttributeTagInfo, out FILE_ATTRIBUTE_TAG_INFO tag, (uint)Marshal.SizeOf<FILE_ATTRIBUTE_TAG_INFO>()))
                link = LeadsElsewhere(tag.ReparseTag);
            else
                unclear = true;
        }

        string? final = FinalPath(handle, VOLUME_NAME_DOS), onVolume = FinalPath(handle, VOLUME_NAME_GUID);
        if (final is not null && final.StartsWith(@"\\?\UNC\", StringComparison.OrdinalIgnoreCase))
            return new TrashFacts(Drive: DriveType.Network);
        int end = onVolume?.IndexOf('}') ?? -1;
        if (final is null || end < 0)
            return new TrashFacts(IsLink: link, IsUnclear: unclear, File: file); // nothing is known of its bin
        string volume = onVolume![..(end + 1)];
        place = Plain(final);
        return new TrashFacts(
            IsLink: link,
            IsOnlineOnly: (info.dwFileAttributes & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)) != 0,
            Drive: (DriveType)GetDriveTypeW(volume + '\\'),
            Size: (long)info.nFileSizeHigh << 32 | info.nFileSizeLow,
            BinRoom: BinRoom(volume),
            AccessDenied: denied,
            InUse: inUse,
            File: file,
            IsUnclear: unclear,
            HasOddName: TrashPath.ProblemOf(final) is not null);
    }

    /// <summary>The tag stands for another name, as a symbolic link does. A file that OneDrive keeps has a tag as well, and
    /// is a file all the same.</summary>
    internal static bool LeadsElsewhere(uint reparseTag) => (reparseTag & 0x20000000) != 0; // IsReparseTagNameSurrogate

    private static FileIdentity? IdentityOf(SafeFileHandle handle, BY_HANDLE_FILE_INFORMATION info)
    {
        if (GetFileInformationByHandleEx(handle, FileIdInfo, out FILE_ID_INFO id, (uint)Marshal.SizeOf<FILE_ID_INFO>()))
            return new FileIdentity(id.VolumeSerialNumber, id.FileIdLow, id.FileIdHigh);
        // What other file systems have. On FAT it is a place in the folder, which the next file may get.
        ulong index = (ulong)info.nFileIndexHigh << 32 | info.nFileIndexLow;
        ulong created = (ulong)(uint)info.ftCreationTime.dwHighDateTime << 32 | (uint)info.ftCreationTime.dwLowDateTime;
        return index == 0 ? null : new FileIdentity(info.dwVolumeSerialNumber, index, created);
    }

    /// <summary>Open the file itself, not what a link leads to, as somebody who wants to delete it.</summary>
    private static SafeFileHandle Open(string path, out TrashFacts? refused, out bool denied, out bool inUse)
    {
        refused = null;
        denied = inUse = false;
        string name = NetworkPath.Extended(Path.GetFullPath(path));
        SafeFileHandle handle = CreateFileW(name, DELETE | FILE_READ_ATTRIBUTES, FILE_SHARE_ALL, 0, OPEN_EXISTING, OPEN_ITSELF, 0);
        if (!handle.IsInvalid)
            return handle;
        int error = Marshal.GetLastPInvokeError();
        inUse = error == ERROR_SHARING_VIOLATION;
        denied = error == ERROR_ACCESS_DENIED;
        if (inUse || denied) // its attributes can be read all the same
        {
            handle.Dispose();
            handle = CreateFileW(name, FILE_READ_ATTRIBUTES, FILE_SHARE_ALL, 0, OPEN_EXISTING, OPEN_ITSELF, 0);
            if (!handle.IsInvalid)
                return handle;
            error = Marshal.GetLastPInvokeError();
        }
        refused = IsNotFound(error) ? new TrashFacts(Exists: false)
            : error == ERROR_ACCESS_DENIED ? new TrashFacts(AccessDenied: true)
            : new TrashFacts(IsUnclear: true);
        return handle;
    }

    private static bool IsNotFound(int error) => error is ERROR_FILE_NOT_FOUND or ERROR_PATH_NOT_FOUND;

    private static string? FinalPath(SafeFileHandle handle, uint form)
    {
        var text = new char[32768];
        uint length = GetFinalPathNameByHandleW(handle, text, (uint)text.Length, form);
        return length == 0 || length >= text.Length ? null : new string(text, 0, (int)length);
    }

    /// <summary>The settings of the Recycle Bin: those of the drive, and what a policy says.</summary>
    /// <param name="volume"><c>\\?\Volume{…}</c></param>
    private static long? BinRoom(string volume)
    {
        try
        {
            string own = @"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\" + volume[volume.IndexOf('{')..];
            const string policy = @"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
            long driveSize = GetDiskFreeSpaceExW(volume + '\\', out _, out ulong total, out _) ? (long)total : 0;
            return RecycleBinRoom.From(
                Setting(HKEY_CURRENT_USER, own, "NukeOnDelete"), Setting(HKEY_CURRENT_USER, own, "MaxCapacity"),
                [Setting(HKEY_LOCAL_MACHINE, policy, "NoRecycleFiles"), Setting(HKEY_CURRENT_USER, policy, "NoRecycleFiles")],
                [Setting(HKEY_LOCAL_MACHINE, policy, "RecycleBinSize"), Setting(HKEY_CURRENT_USER, policy, "RecycleBinSize")],
                driveSize);
        }
        catch (Win32Exception)
        {
            return null;
        }
    }

    /// <summary>A number from the registry, or null when it is not there. Throws for anything else: RegistryKey says null
    /// for a value it failed to read as well, and that would pass for a bin without a limit.</summary>
    private static object? Setting(int root, string key, string name)
    {
        uint size = sizeof(int);
        int error = RegGetValueW(root, key, name, RRF_RT_REG_DWORD, 0, out int number, ref size);
        return error == 0 ? number : IsNotFound(error) ? null : throw new Win32Exception(error);
    }

    public RecycleResult Recycle(string path, FileIdentity? expected = null)
    {
        RecycleResult result = RecycleResult.Unchecked;
        var thread = new Thread(() =>
        {
            try { result = RecycleHere(path, expected); }
            catch { result = RecycleResult.Unchecked; } // it would end the player
        }) { IsBackground = true, Name = "recycle bin" };
        thread.SetApartmentState(ApartmentState.STA); // as the shell wants it
        thread.Start();
        thread.Join();
        return result;
    }

    private RecycleResult RecycleHere(string path, FileIdentity? expected)
    {
        IFileOperation? operation = null;
        IShellItem? item = null;
        Sink? sink = null;
        bool handedOver = false;
        try
        {
            TrashFacts facts = Look(path, out string? place);
            if (!facts.Exists)
                return RecycleResult.Gone;
            expected ??= facts.File;
            if (place is null || !HistoryTrash.MayStillGo(facts, expected))
                return RecycleResult.NotMoved;
            // From here on by the place that was looked at, so that the shell uses the Recycle Bin of that drive.
            sink = new Sink(() => HistoryTrash.MayStillGo(Look(place), expected), log);
            operation = (IFileOperation)new FileOperationRcw();
            Marshal.ThrowExceptionForHR(operation.SetOperationFlags(
                FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOFX_EARLYFAILURE | FOF_WANTNUKEWARNING
                | FOF_NO_CONNECTED_ELEMENTS // the file alone, not what Windows thinks belongs to it
                | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI));
            Marshal.ThrowExceptionForHR(SHCreateItemFromParsingName(place, 0, typeof(IShellItem).GUID, out item));
            Marshal.ThrowExceptionForHR(operation.DeleteItem(item, sink));
            handedOver = true;
            Marshal.ThrowExceptionForHR(operation.PerformOperations());
        }
        catch (Exception ex) { log(ex); }
        finally
        {
            if (item is not null)
                Marshal.ReleaseComObject(item);
            if (operation is not null)
                Marshal.ReleaseComObject(operation);
        }
        handedOver &= sink?.Stopped != true;
        return RecycleResults.After(sink?.InBin == true, handedOver, handedOver ? IsThere(path, expected) : true);
    }

    /// <summary>The form the shell reads: without <c>\\?\</c>.</summary>
    private static string Plain(string place) => place.StartsWith(@"\\?\", StringComparison.Ordinal) ? place[4..] : place;

    /// <summary>Whether this very file still has its name. Null when Windows doesn't say.</summary>
    private static bool? IsThere(string path, FileIdentity? file)
    {
        try
        {
            using SafeFileHandle handle = CreateFileW(NetworkPath.Extended(Path.GetFullPath(path)), FILE_READ_ATTRIBUTES,
                FILE_SHARE_ALL, 0, OPEN_EXISTING, OPEN_ITSELF, 0);
            if (handle.IsInvalid)
                return IsNotFound(Marshal.GetLastPInvokeError()) ? false : null;
            return GetFileInformationByHandle(handle, out BY_HANDLE_FILE_INFORMATION info) && IdentityOf(handle, info) is { } found
                ? found == file : null;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or ArgumentException or NotSupportedException)
        {
            return null;
        }
    }

    /// <summary>Asked by the shell before it deletes the file, and told afterwards.</summary>
    /// <param name="mayGo">Looks at the file once more.</param>
    [ComVisible(true), ClassInterface(ClassInterfaceType.None)]
    internal sealed class Sink(Func<bool> mayGo, Action<Exception> log) : IFileOperationProgressSink
    {
        private bool _recycles;

        /// <summary>The shell was told to leave the file.</summary>
        public bool Stopped { get; private set; }

        /// <summary>Windows named the place of the file in the Recycle Bin.</summary>
        public bool InBin { get; private set; }

        public int PreDeleteItem(uint dwFlags, IntPtr psiItem)
        {
            _recycles = false;
            try { _recycles = (dwFlags & TSF_DELETE_RECYCLE_IF_POSSIBLE) != 0 && mayGo(); }
            catch (Exception ex) { log(ex); }
            Stopped = !_recycles;
            return _recycles ? S_OK : E_ABORT;
        }

        public int PostDeleteItem(uint dwFlags, IntPtr psiItem, int hrDelete, IntPtr psiNewlyCreated)
        {
            InBin = _recycles && hrDelete >= 0 && psiNewlyCreated != 0; // null for a file that was deleted for good
            return S_OK;
        }

        // Nothing but one deletion was asked for.
        public int PreRenameItem(uint dwFlags, IntPtr psiItem, IntPtr pszNewName) => E_ABORT;
        public int PreMoveItem(uint dwFlags, IntPtr psiItem, IntPtr psiFolder, IntPtr pszNewName) => E_ABORT;
        public int PreCopyItem(uint dwFlags, IntPtr psiItem, IntPtr psiFolder, IntPtr pszNewName) => E_ABORT;
        public int PreNewItem(uint dwFlags, IntPtr psiFolder, IntPtr pszNewName) => E_ABORT;

        public int StartOperations() => S_OK;
        public int FinishOperations(int hrResult) => S_OK;
        public int PostRenameItem(uint dwFlags, IntPtr psiItem, IntPtr pszNewName, int hrRename, IntPtr psiNewlyCreated) => S_OK;
        public int PostMoveItem(uint dwFlags, IntPtr psiItem, IntPtr psiFolder, IntPtr pszNewName, int hrMove, IntPtr psiNewlyCreated) => S_OK;
        public int PostCopyItem(uint dwFlags, IntPtr psiItem, IntPtr psiFolder, IntPtr pszNewName, int hrCopy, IntPtr psiNewlyCreated) => S_OK;
        public int PostNewItem(uint dwFlags, IntPtr psiFolder, IntPtr pszNewName, IntPtr pszTemplateName, uint dwFileAttributes, int hrNew, IntPtr psiNewItem) => S_OK;
        public int UpdateProgress(uint iWorkTotal, uint iWorkSoFar) => S_OK;
        public int ResetTimer() => S_OK;
        public int PauseTimer() => S_OK;
        public int ResumeTimer() => S_OK;
    }

    private const int S_OK = 0;
    private const int E_ABORT = unchecked((int)0x80004004);
    private const uint TSF_DELETE_RECYCLE_IF_POSSIBLE = 0x80;

    private const uint FOF_SILENT = 0x4;
    private const uint FOF_NOCONFIRMATION = 0x10;
    private const uint FOF_ALLOWUNDO = 0x40;
    private const uint FOF_NOERRORUI = 0x400;
    private const uint FOF_NO_CONNECTED_ELEMENTS = 0x2000;
    private const uint FOF_WANTNUKEWARNING = 0x4000;
    private const uint FOFX_RECYCLEONDELETE = 0x80000;
    private const uint FOFX_EARLYFAILURE = 0x100000;

    private const uint DELETE = 0x10000;
    private const uint FILE_READ_ATTRIBUTES = 0x80;
    private const uint FILE_SHARE_ALL = 7; // read, write, delete
    private const uint OPEN_EXISTING = 3;
    private const uint OPEN_ITSELF = 0x02200000; // FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
    private const uint FILE_ATTRIBUTE_DIRECTORY = 0x10;
    private const uint FILE_ATTRIBUTE_REPARSE_POINT = 0x400;
    private const uint FILE_ATTRIBUTE_OFFLINE = 0x1000;
    private const uint FILE_ATTRIBUTE_RECALL_ON_OPEN = 0x40000;
    private const uint FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS = 0x400000;
    private const uint VOLUME_NAME_DOS = 0;
    private const uint VOLUME_NAME_GUID = 1;
    private const int FileAttributeTagInfo = 9;
    private const int FileIdInfo = 18;
    private const int ERROR_FILE_NOT_FOUND = 2;
    private const int ERROR_PATH_NOT_FOUND = 3;
    private const int ERROR_ACCESS_DENIED = 5;
    private const int ERROR_SHARING_VIOLATION = 32;
    private const int HKEY_CURRENT_USER = unchecked((int)0x80000001); // extended with its sign, as Windows has it
    private const int HKEY_LOCAL_MACHINE = unchecked((int)0x80000002);
    private const uint RRF_RT_REG_DWORD = 0x10;

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern SafeFileHandle CreateFileW(string lpFileName, uint dwDesiredAccess, uint dwShareMode,
        IntPtr lpSecurityAttributes, uint dwCreationDisposition, uint dwFlagsAndAttributes, IntPtr hTemplateFile);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetFileInformationByHandle(SafeFileHandle hFile, out BY_HANDLE_FILE_INFORMATION lpFileInformation);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetFileInformationByHandleEx(SafeFileHandle hFile, int fileInformationClass, out FILE_ID_INFO lpFileInformation, uint dwBufferSize);

    [DllImport("kernel32.dll", SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetFileInformationByHandleEx(SafeFileHandle hFile, int fileInformationClass, out FILE_ATTRIBUTE_TAG_INFO lpFileInformation, uint dwBufferSize);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern uint GetFinalPathNameByHandleW(SafeFileHandle hFile, [Out] char[] lpszFilePath, uint cchFilePath, uint dwFlags);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    private static extern uint GetDriveTypeW(string lpRootPathName);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool GetDiskFreeSpaceExW(string lpDirectoryName, out ulong lpFreeBytesAvailableToCaller,
        out ulong lpTotalNumberOfBytes, out ulong lpTotalNumberOfFreeBytes);

    [DllImport("advapi32.dll", CharSet = CharSet.Unicode)]
    private static extern int RegGetValueW(nint hkey, string lpSubKey, string lpValue, uint dwFlags, nint pdwType, out int pvData, ref uint pcbData);

    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    private static extern int SHCreateItemFromParsingName(string pszPath, IntPtr pbc, in Guid riid, out IShellItem ppv);

    [StructLayout(LayoutKind.Sequential)]
    private struct BY_HANDLE_FILE_INFORMATION
    {
        public uint dwFileAttributes;
        public System.Runtime.InteropServices.ComTypes.FILETIME ftCreationTime, ftLastAccessTime, ftLastWriteTime;
        public uint dwVolumeSerialNumber, nFileSizeHigh, nFileSizeLow, nNumberOfLinks, nFileIndexHigh, nFileIndexLow;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct FILE_ID_INFO
    {
        public ulong VolumeSerialNumber, FileIdLow, FileIdHigh;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct FILE_ATTRIBUTE_TAG_INFO
    {
        public uint FileAttributes, ReparseTag;
    }

    [ComImport, Guid("3ad05575-8857-4850-9277-11b85bdb8e09")]
    private class FileOperationRcw { }

    [ComImport, Guid("43826d1e-e718-42ee-bc55-a1e261c37bfe"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IShellItem { } // only handed on

    // The vtable in order, up to the last method that is called.
    [ComImport, Guid("947aab5f-0a5c-4c13-b4d6-4bf7836fc9f8"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IFileOperation
    {
        [PreserveSig] int Advise(IFileOperationProgressSink pfops, out uint pdwCookie);
        [PreserveSig] int Unadvise(uint dwCookie);
        [PreserveSig] int SetOperationFlags(uint dwOperationFlags);
        [PreserveSig] int SetProgressMessage([MarshalAs(UnmanagedType.LPWStr)] string pszMessage);
        [PreserveSig] int SetProgressDialog(IntPtr popd);
        [PreserveSig] int SetProperties(IntPtr pproparray);
        [PreserveSig] int SetOwnerWindow(IntPtr hwndOwner);
        [PreserveSig] int ApplyPropertiesToItem(IShellItem psiItem);
        [PreserveSig] int ApplyPropertiesToItems(IntPtr punkItems);
        [PreserveSig] int RenameItem(IShellItem psiItem, [MarshalAs(UnmanagedType.LPWStr)] string pszNewName, IFileOperationProgressSink? pfopsItem);
        [PreserveSig] int RenameItems(IntPtr pUnkItems, [MarshalAs(UnmanagedType.LPWStr)] string pszNewName);
        [PreserveSig] int MoveItem(IShellItem psiItem, IShellItem psiDestinationFolder, [MarshalAs(UnmanagedType.LPWStr)] string? pszNewName, IFileOperationProgressSink? pfopsItem);
        [PreserveSig] int MoveItems(IntPtr punkItems, IShellItem psiDestinationFolder);
        [PreserveSig] int CopyItem(IShellItem psiItem, IShellItem psiDestinationFolder, [MarshalAs(UnmanagedType.LPWStr)] string? pszCopyName, IFileOperationProgressSink? pfopsItem);
        [PreserveSig] int CopyItems(IntPtr punkItems, IShellItem psiDestinationFolder);
        [PreserveSig] int DeleteItem(IShellItem psiItem, IFileOperationProgressSink pfopsItem);
        [PreserveSig] int DeleteItems(IntPtr punkItems);
        [PreserveSig] int NewItem(IShellItem psiDestinationFolder, uint dwFileAttributes, [MarshalAs(UnmanagedType.LPWStr)] string pszName,
            [MarshalAs(UnmanagedType.LPWStr)] string? pszTemplateName, IFileOperationProgressSink? pfopsItem);
        [PreserveSig] int PerformOperations();
    }

    [ComImport, Guid("04b0f1a7-9490-44bc-96e1-4296a31252e2"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    internal interface IFileOperationProgressSink
    {
        [PreserveSig] int StartOperations();
        [PreserveSig] int FinishOperations(int hrResult);
        [PreserveSig] int PreRenameItem(uint dwFlags, IntPtr psiItem, IntPtr pszNewName);
        [PreserveSig] int PostRenameItem(uint dwFlags, IntPtr psiItem, IntPtr pszNewName, int hrRename, IntPtr psiNewlyCreated);
        [PreserveSig] int PreMoveItem(uint dwFlags, IntPtr psiItem, IntPtr psiDestinationFolder, IntPtr pszNewName);
        [PreserveSig] int PostMoveItem(uint dwFlags, IntPtr psiItem, IntPtr psiDestinationFolder, IntPtr pszNewName, int hrMove, IntPtr psiNewlyCreated);
        [PreserveSig] int PreCopyItem(uint dwFlags, IntPtr psiItem, IntPtr psiDestinationFolder, IntPtr pszNewName);
        [PreserveSig] int PostCopyItem(uint dwFlags, IntPtr psiItem, IntPtr psiDestinationFolder, IntPtr pszNewName, int hrCopy, IntPtr psiNewlyCreated);
        [PreserveSig] int PreDeleteItem(uint dwFlags, IntPtr psiItem);
        [PreserveSig] int PostDeleteItem(uint dwFlags, IntPtr psiItem, int hrDelete, IntPtr psiNewlyCreated);
        [PreserveSig] int PreNewItem(uint dwFlags, IntPtr psiDestinationFolder, IntPtr pszNewName);
        [PreserveSig] int PostNewItem(uint dwFlags, IntPtr psiDestinationFolder, IntPtr pszNewName, IntPtr pszTemplateName, uint dwFileAttributes, int hrNew, IntPtr psiNewItem);
        [PreserveSig] int UpdateProgress(uint iWorkTotal, uint iWorkSoFar);
        [PreserveSig] int ResetTimer();
        [PreserveSig] int PauseTimer();
        [PreserveSig] int ResumeTimer();
    }
}
