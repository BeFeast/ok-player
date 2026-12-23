using System;
using System.IO;
using System.Threading.Tasks;
using Windows.Graphics.Imaging;
using Windows.Storage.Streams;

namespace OkPlayer.App.Views;

/// <summary>Pictures for a feedback report.</summary>
internal static class FeedbackImage
{
    /// <summary>Encode a picture as a new PNG of at most <paramref name="limit"/> bytes, smaller when it has to be.
    /// Only the pixels are taken: a photo's location or a file's comments do not reach the public tracker. Null
    /// when even the smallest size is too large.</summary>
    public static async Task<byte[]?> EncodeAsync(IRandomAccessStream source, int limit)
    {
        BitmapDecoder decoder = await BitmapDecoder.CreateAsync(source);
        uint longest = Math.Max(decoder.PixelWidth, decoder.PixelHeight);
        // The sizes the Linux shell tries.
        foreach (uint edge in new uint[] { uint.MaxValue, 2560, 1920, 1280 })
        {
            if (edge != uint.MaxValue && edge >= longest)
                continue;
            double scale = Math.Min(1, (double)edge / longest);
            var transform = new BitmapTransform
            {
                ScaledWidth = Math.Max(1, (uint)(decoder.PixelWidth * scale)),
                ScaledHeight = Math.Max(1, (uint)(decoder.PixelHeight * scale)),
                InterpolationMode = BitmapInterpolationMode.Fant,
            };
            using SoftwareBitmap bitmap = await decoder.GetSoftwareBitmapAsync(BitmapPixelFormat.Bgra8,
                BitmapAlphaMode.Premultiplied, transform, ExifOrientationMode.RespectExifOrientation,
                ColorManagementMode.ColorManageToSRgb);
            using var output = new InMemoryRandomAccessStream();
            BitmapEncoder encoder = await BitmapEncoder.CreateAsync(BitmapEncoder.PngEncoderId, output);
            encoder.SetSoftwareBitmap(bitmap);
            await encoder.FlushAsync();
            if (output.Size > (ulong)limit)
                continue;
            var png = new byte[(int)output.Size];
            await output.GetInputStreamAt(0).AsStreamForRead().ReadExactlyAsync(png);
            return png;
        }
        return null;
    }
}
