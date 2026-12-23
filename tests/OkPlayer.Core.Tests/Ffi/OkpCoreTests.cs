using System.Reflection;
using System.Runtime.InteropServices;
using OkPlayer.Core.Ffi;

namespace OkPlayer.Core.Tests.Ffi;

/// <summary>Loading the real okp-ffi library, and refusing everything that is not it.</summary>
public sealed class OkpCoreTests : IDisposable
{
    private readonly string _scratch = Directory.CreateTempSubdirectory("okp-ffi-tests-").FullName;

    private static string RealLibrary => Path.Combine(AppContext.BaseDirectory, OkpCore.LibraryFileName);

    public void Dispose() => Directory.Delete(_scratch, recursive: true);

    [Fact]
    public void The_library_next_to_the_application_loads()
    {
        Assert.True(OkpCore.TryLoad(out var failure), failure?.ToString());
        Assert.Null(failure);
        OkpCore.EnsureLoaded();
    }

    [Fact]
    public void Every_declared_function_is_exported()
    {
        var library = OkpCore.Load(RealLibrary, OkpCore.ExpectedAbiVersion);
        try
        {
            var names = typeof(NativeMethods).GetMethods(BindingFlags.Static | BindingFlags.NonPublic)
                .Select(method => method.Name).Where(name => name.StartsWith("okp_")).ToList();

            Assert.Equal(30, names.Count);
            Assert.All(names, name => Assert.True(NativeLibrary.TryGetExport(library, name, out _), name));
        }
        finally
        {
            NativeLibrary.Free(library);
        }
    }

    [Theory]
    [InlineData(OkpCore.ExpectedAbiVersion + 1)]
    [InlineData(OkpCore.ExpectedAbiVersion - 1)]
    public void Another_abi_version_is_refused(uint expected)
    {
        var failure = Assert.Throws<OkpCoreException>(() => OkpCore.Load(RealLibrary, expected));

        Assert.Equal(OkpCoreFailure.AbiMismatch, failure.Failure);
        Assert.Contains($"ABI version {OkpCore.ExpectedAbiVersion}", failure.Message);
        Assert.Contains($"needs {expected}", failure.Message);
    }

    [Fact]
    public void A_missing_library_is_reported_as_missing()
    {
        var failure = Assert.Throws<OkpCoreException>(
            () => OkpCore.Load(Path.Combine(_scratch, OkpCore.LibraryFileName), OkpCore.ExpectedAbiVersion));

        Assert.Equal(OkpCoreFailure.LibraryMissing, failure.Failure);
    }

    [Fact]
    public void A_damaged_library_is_reported_as_unloadable()
    {
        var damaged = Path.Combine(_scratch, OkpCore.LibraryFileName);
        File.WriteAllText(damaged, "not a library");

        var failure = Assert.Throws<OkpCoreException>(() => OkpCore.Load(damaged, OkpCore.ExpectedAbiVersion));

        Assert.Equal(OkpCoreFailure.LoadFailed, failure.Failure);
        Assert.NotNull(failure.InnerException);
    }

    [Fact]
    public void A_library_without_the_abi_export_is_refused()
    {
        // Any other native library will do; the runtime always brings its JIT compiler.
        var name = OperatingSystem.IsWindows() ? "clrjit.dll" : OperatingSystem.IsMacOS() ? "libclrjit.dylib" : "libclrjit.so";
        var other = Path.Combine(RuntimeEnvironment.GetRuntimeDirectory(), name);

        var failure = Assert.Throws<OkpCoreException>(() => OkpCore.Load(other, OkpCore.ExpectedAbiVersion));

        Assert.Equal(OkpCoreFailure.NotOkpCore, failure.Failure);
    }
}
