using System;
using System.Collections.Generic;
using System.Linq;
using System.Runtime.InteropServices;

namespace OkPlayer.App;

/// <summary>A native Open dialog via the Win32 Common Item Dialog (IFileOpenDialog), for picks that must start
/// in a given folder: the WinRT <c>FileOpenPicker</c> only offers a few known locations and has no title.</summary>
internal static class Win32OpenDialog
{
    /// <summary>Show an Open dialog owned by <paramref name="ownerHwnd"/>, starting in
    /// <paramref name="folder"/> when it can be opened; returns the chosen full path, or null if the user
    /// cancelled or anything failed. Must be called on the window's UI (STA) thread.</summary>
    public static string? PickFile(IntPtr ownerHwnd, string title, string? folder, string typeLabel,
                                   IEnumerable<string> extensions)
    {
        IFileOpenDialog? dlg = null;
        try
        {
            dlg = (IFileOpenDialog)new FileOpenDialogRcw();
            dlg.SetFileTypes(1, new[]
            {
                new Win32SaveDialog.COMDLG_FILTERSPEC { pszName = typeLabel, pszSpec = string.Join(";", extensions.Select(ext => "*" + ext)) },
            });
            dlg.SetTitle(title);
            dlg.GetOptions(out uint opts);
            dlg.SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST);
            if (folder is not null && SHCreateItemFromParsingName(folder, IntPtr.Zero, typeof(Win32SaveDialog.IShellItem).GUID, out var start) >= 0)
            {
                try { dlg.SetFolder(start); }
                finally { Marshal.ReleaseComObject(start); }
            }

            int hr = dlg.Show(ownerHwnd);
            if (hr == Win32SaveDialog.ERROR_CANCELLED)
                return null;
            Marshal.ThrowExceptionForHR(hr);

            dlg.GetResult(out Win32SaveDialog.IShellItem item);
            try
            {
                item.GetDisplayName(Win32SaveDialog.SIGDN_FILESYSPATH, out IntPtr pszPath);
                try { return Marshal.PtrToStringUni(pszPath); }
                finally { Marshal.FreeCoTaskMem(pszPath); }
            }
            finally { Marshal.ReleaseComObject(item); }
        }
        catch { return null; }
        finally { if (dlg is not null) Marshal.ReleaseComObject(dlg); }
    }

    private const uint FOS_FORCEFILESYSTEM = 0x40;
    private const uint FOS_FILEMUSTEXIST = 0x1000;

    [DllImport("shell32.dll", CharSet = CharSet.Unicode)]
    private static extern int SHCreateItemFromParsingName(string pszPath, IntPtr pbc, in Guid riid, out Win32SaveDialog.IShellItem ppv);

    [ComImport, Guid("DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7")]
    private class FileOpenDialogRcw { }

    // IFileOpenDialog : IFileDialog : IModalWindow — the vtable in order up to the last method we call.
    [ComImport, Guid("d57c7288-d4ad-4768-be02-9d969532d960"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
    private interface IFileOpenDialog
    {
        // IModalWindow
        [PreserveSig] int Show(IntPtr parent);
        // IFileDialog
        void SetFileTypes(uint cFileTypes, [MarshalAs(UnmanagedType.LPArray)] Win32SaveDialog.COMDLG_FILTERSPEC[] rgFilterSpec);
        void SetFileTypeIndex(uint iFileType);
        void GetFileTypeIndex(out uint piFileType);
        void Advise(IntPtr pfde, out uint pdwCookie);
        void Unadvise(uint dwCookie);
        void SetOptions(uint fos);
        void GetOptions(out uint pfos);
        void SetDefaultFolder(Win32SaveDialog.IShellItem psi);
        void SetFolder(Win32SaveDialog.IShellItem psi);
        void GetFolder(out Win32SaveDialog.IShellItem ppsi);
        void GetCurrentSelection(out Win32SaveDialog.IShellItem ppsi);
        void SetFileName([MarshalAs(UnmanagedType.LPWStr)] string pszName);
        void GetFileName([MarshalAs(UnmanagedType.LPWStr)] out string pszName);
        void SetTitle([MarshalAs(UnmanagedType.LPWStr)] string pszTitle);
        void SetOkButtonLabel([MarshalAs(UnmanagedType.LPWStr)] string pszText);
        void SetFileNameLabel([MarshalAs(UnmanagedType.LPWStr)] string pszLabel);
        void GetResult(out Win32SaveDialog.IShellItem ppsi);
    }
}
