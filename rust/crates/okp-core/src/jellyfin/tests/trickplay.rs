use super::*;
use image::{Rgb, RgbImage, codecs::jpeg::JpegEncoder};

const EDITION: &str = "abcdeabcdeabcdeabcdeabcdeabcde00";
const JPEG: &str = "Content-Type: image/jpeg\r\n";

fn manifest() -> Value {
    json!({"Items":[{"Id": ID,"Trickplay":{
        (ID):{"128":{"Width":128,"Height":72,"TileWidth":1,"TileHeight":1,
                     "ThumbnailCount":10,"Interval":1000}},
        (EDITION):{"64":{"Width":64,"Height":32,"TileWidth":2,"TileHeight":2,
                         "ThumbnailCount":5,"Interval":2500}}
    }}]})
}

fn start(
    manifest: Value,
    replies: Vec<(u16, Vec<u8>, &'static str)>,
) -> (
    Jellyfin,
    String,
    DirectStream,
    thread::JoinHandle<Vec<Request>>,
) {
    let info = json!({"MediaSources":[
        {"Id":ID,"Protocol":"File","SupportsDirectPlay":true,"Container":"mkv"},
        {"Id":EDITION,"Protocol":"File","SupportsDirectPlay":true,"Container":"mp4"}
    ]});
    let mut responses = vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, info.to_string().into_bytes(), ""),
        (206, vec![7], PROBE),
        (200, manifest.to_string().into_bytes(), ""),
    ];
    responses.extend(replies);
    let (address, calls) = serve_with_headers(responses);
    let mut client = signed_in(&address);
    let result = request(
        &mut client,
        json!({"action":"play","id":ID,"version":EDITION}),
    );
    let uri = result["stream"].as_str().unwrap().to_owned();
    assert!(has_trickplay_source(&uri));
    assert!(trickplay_time(&uri, 1.0).is_none());
    assert!(chapter_frame(&uri, 0.0, None).is_none());
    let stream = DirectStream::open(&uri).unwrap();
    assert!(has_trickplay_source(&uri));
    assert!(DirectStream::open(&uri).is_none());
    (client, uri, stream, calls)
}

fn sheet(colors: [[u8; 3]; 4]) -> Vec<u8> {
    let image = RgbImage::from_fn(128, 64, |x, y| Rgb(colors[(x / 64 + y / 32 * 2) as usize]));
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, 95)
        .encode_image(&image)
        .unwrap();
    jpeg
}

#[test]
fn selected_edition_uses_its_own_grid_and_reuses_a_sheet_until_logout() {
    let page = sheet([[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0]]);
    let last = sheet([[255, 0, 255], [0; 3], [0; 3], [0; 3]]);
    let (mut client, uri, _reader, calls) = start(
        manifest(),
        vec![(200, page, JPEG), (200, last, JPEG), (204, vec![], "")],
    );
    assert!(trickplay_preview(&uri, f64::NAN).is_none());
    for (time, expected_bgr) in [
        (2.499, [0, 0, 255]),
        (2.5, [0, 255, 0]),
        (5.0, [255, 0, 0]),
        (9.999, [0, 255, 255]),
        (10.0, [255, 0, 255]),
        (12.5, [255, 0, 255]),
    ] {
        let pixels = trickplay_preview(&uri, time).unwrap();
        assert_eq!(pixels.len(), 160 * 90 * 4);
        // A 2:1 cell fits within 160×90 with five black rows above and below.
        assert_eq!(&pixels[..160 * 5 * 4], &[0; 160 * 5 * 4]);
        let middle = (45 * 160 + 80) * 4;
        for (actual, expected) in pixels[middle..middle + 3].iter().zip(expected_bgr) {
            assert!(
                actual.abs_diff(expected) <= 5,
                "wrong cell or channel at {time}"
            );
        }
    }
    assert_eq!(trickplay_time(&uri, 7.49), Some(5.0));
    assert_eq!(trickplay_time(&uri, 12.5), Some(10.0));
    assert_eq!(request(&mut client, json!({"action":"logout"})), json!({}));
    assert!(!has_trickplay_source(&uri));
    assert!(trickplay_time(&uri, 10.0).is_none());
    assert!(trickplay_preview(&uri, 10.0).is_none());
    assert!(chapter_frame(&uri, 10.0, None).is_none());
    let calls = calls.join().unwrap();
    assert!(
        calls[4]
            .line
            .starts_with(&format!("GET /jf/Items?ids={ID}&fields=Trickplay "))
    );
    for (i, request) in calls[5..7].iter().enumerate() {
        assert!(request.line.starts_with(&format!(
            "GET /jf/Videos/{ID}/Trickplay/64/{i}.jpg?mediaSourceId={EDITION} "
        )));
    }
    for call in &calls[4..7] {
        assert!(call.auth.contains("private-token"));
        assert!(!call.line.contains("private-token"));
        assert!(call.range.is_empty());
    }
    assert!(calls[7].line.starts_with("POST /jf/Sessions/Logout "));
}

#[test]
fn chapter_frames_use_the_first_sample_inside_each_range_and_share_hover_sheets() {
    let page = sheet([[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0]]);
    let last = sheet([[255, 0, 255], [0; 3], [0; 3], [0; 3]]);
    let (_client, uri, reader, calls) =
        start(manifest(), vec![(200, page, JPEG), (200, last, JPEG)]);

    for (start, end) in [
        (-1.0, None),
        (f64::NAN, None),
        (f64::INFINITY, None),
        (1.0, Some(f64::NAN)),
        (1.0, Some(f64::INFINITY)),
        (1.0, Some(-1.0)),
        (1.0, Some(0.5)),
        (1.0, Some(1.0)),
    ] {
        assert!(chapter_frame(&uri, start, end).is_none());
    }
    // Bad input must not even load the index.
    assert!(trickplay_time(&uri, 0.0).is_none());

    let first = chapter_frame(&uri, 0.0, Some(0.01)).unwrap();
    let second = chapter_frame(&uri, 0.01, Some(5.0)).unwrap();
    assert_ne!(first, second);
    assert_eq!(first, trickplay_preview(&uri, 0.01).unwrap());
    assert_eq!(second, trickplay_preview(&uri, 2.5).unwrap());
    assert_eq!(second, chapter_frame(&uri, 2.5, Some(2.51)).unwrap());

    // Neither a gap nor a start after the final image may evict sheet zero
    // or put a subsequent hover into the network retry delay.
    assert!(chapter_frame(&uri, 7.501, Some(10.0)).is_none());
    assert!(chapter_frame(&uri, 10.001, None).is_none());
    assert!(chapter_frame(&uri, f64::MAX, None).is_none());
    assert_eq!(first, trickplay_preview(&uri, 0.0).unwrap());
    let last = chapter_frame(&uri, 7.501, None).unwrap();
    assert_eq!(last, trickplay_preview(&uri, 10.0).unwrap());
    assert_eq!(last, chapter_frame(&uri, 10.0, None).unwrap());
    drop(reader);
    assert!(chapter_frame(&uri, 10.0, None).is_none());

    let calls = calls.join().unwrap();
    for (index, request) in calls[5..].iter().enumerate() {
        assert!(request.line.starts_with(&format!(
            "GET /jf/Videos/{ID}/Trickplay/64/{index}.jpg?mediaSourceId={EDITION} "
        )));
    }
}

#[test]
fn missing_wrong_edition_and_unsafe_grids_disable_only_the_preview() {
    for (key, value) in [
        ("Interval", json!(0)),
        ("ThumbnailCount", json!(0)),
        ("ThumbnailCount", json!(u32::MAX)),
        ("Width", json!("64")),
        ("Height", json!(0)),
        ("TileWidth", json!(u32::MAX)),
        ("TileHeight", json!(0)),
        ("TileWidth", json!(128)), // 8192×64 is valid, increase height below
        ("Missing", Value::Null),
    ] {
        let mut data = manifest();
        let versions = &mut data["Items"][0]["Trickplay"];
        if key == "Missing" {
            versions.as_object_mut().unwrap().remove(EDITION);
        } else {
            let grid = &mut versions[EDITION]["64"];
            grid[key] = value;
            if grid["TileWidth"] == 128 {
                grid["TileHeight"] = json!(128);
            }
        }
        let (client, uri, mut reader, calls) = start(
            data,
            vec![(
                206,
                vec![1, 2, 3],
                "Content-Range: bytes 2097152-2097154/2097155\r\n",
            )],
        );
        assert!(chapter_frame(&uri, 0.5, None).is_none());
        assert!(!has_trickplay_source(&uri));
        assert!(trickplay_preview(&uri, 4.5).is_none());
        assert!(reader.seek_to(2_097_152));
        assert_eq!(reader.read_chunk(3).unwrap(), [1, 2, 3]);
        assert_eq!(calls.join().unwrap()[5].range, "bytes=2097152-2097154");
        drop(client);
    }
}

#[test]
fn invalid_jpeg_mismatched_dimensions_and_access_denial_return_no_frame() {
    let mut wrong_shape = Vec::new();
    JpegEncoder::new(&mut wrong_shape)
        .encode_image(&RgbImage::new(128, 96))
        .unwrap();
    for response in [
        (200, b"not an image".to_vec(), JPEG),
        (200, wrong_shape, JPEG),
        (403, vec![], ""),
        (404, vec![], ""),
    ] {
        let (_client, uri, reader, calls) = start(manifest(), vec![response]);
        assert!(trickplay_preview(&uri, 0.0).is_none());
        assert!(trickplay_preview(&uri, 2.5).is_none());
        drop(reader);
        assert!(!has_trickplay_source(&uri));
        assert!(trickplay_preview(&uri, 1.0).is_none());
        calls.join().unwrap();
    }
}

#[test]
fn movie_details_preview_and_crew_portrait_expire_on_logout() {
    let image = sheet([[180, 0, 0]; 4]);
    let row = json!({"Id":ID,"Type":"Movie","Name":"Example",
        "People":[{"Id":EDITION,"Type":"Director","Name":"A. Director"}],
        "Chapters":[{"Name":"Beginning","StartPositionTicks":0}]});
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, playback_info(EDITION), ""),
        (200, json!({"Items":[row]}).to_string().into_bytes(), ""),
        (200, image.clone(), JPEG),
        (200, manifest().to_string().into_bytes(), ""),
        (200, image, JPEG),
        (204, vec![], ""),
    ]);
    let mut client = signed_in(&address);
    let page = request(&mut client, json!({"action":"details","id":ID}));
    let key = page["details"]["key"].as_str().unwrap();
    assert_eq!(page["details"]["crew"][0]["name"], "A. Director");
    assert!(focus_portrait(key, 0).is_some());
    assert!(chapter_frame(key, 0., None).is_some());
    request(&mut client, json!({"action":"logout"}));
    assert!(chapter_frame(key, 0., None).is_none());
    assert!(focus_portrait(key, 0).is_none());
    let calls = calls.join().unwrap();
    assert!(calls[4].line.contains(EDITION));
    assert!(calls[6].line.contains(EDITION));
}
