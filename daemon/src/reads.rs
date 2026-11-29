//! Catalogue reads over the streaming session, which need no Web API app.
//!
//! Follows `src/session_reads.rs` of Spotifast (MIT, see third_party/spotifast/LICENSE),
//! reduced to the rows a watch shows.

use std::collections::HashMap;

use anyhow::{Context, Result, anyhow, bail};
use librespot_core::{FileId, Session, SpotifyUri, spotify_id::SpotifyId};
use librespot_metadata::Playlist;
use librespot_protocol::{
    extended_metadata::{
        BatchedEntityRequest, BatchedExtensionResponse, EntityRequest, ExtensionQuery,
    },
    extension_kind::ExtensionKind,
    metadata::{Episode as EpisodeMessage, Track as TrackMessage},
    playlist4_external::{Item, ListItems, MetaItem, SelectedListContent},
};
use protobuf::{EnumOrUnknown, Message as _};
use serde::Serialize;

const ROOTLIST_PAGE: usize = 500;
const COLLECTION_PAGE: i32 = 500;
/// Pages of a collection set read at most: 10 000 rows.
const COLLECTION_PAGES: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PlaylistRow {
    pub uri: String,
    pub name: String,
    pub total: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TrackRow {
    pub uri: String,
    /// The row's place in its list, where playback starts.
    pub index: u32,
    pub title: String,
    pub artists: String,
    pub duration_ms: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TrackPage {
    pub total: u32,
    pub offset: u32,
    pub items: Vec<TrackRow>,
}

/// The account's playlists, in Spotify's order, folders flattened.
pub async fn library(session: &Session) -> Result<Vec<PlaylistRow>> {
    let mut rows = Vec::new();
    let mut from = 0;
    loop {
        let bytes = session
            .spclient()
            .get_rootlist(from, Some(ROOTLIST_PAGE))
            .await
            .context("rootlist")?;
        let answer = SelectedListContent::parse_from_bytes(&bytes)?;
        let Some(page) = answer.contents.into_option() else {
            break;
        };
        rows.extend(playlist_rows(&page)?);
        if !page.truncated() || page.items.is_empty() {
            break;
        }
        from += page.items.len();
    }
    Ok(rows)
}

fn playlist_rows(page: &ListItems) -> Result<Vec<PlaylistRow>> {
    if page.meta_items.len() != page.items.len() {
        bail!(
            "rootlist answered {} rows with {} details",
            page.items.len(),
            page.meta_items.len()
        );
    }
    Ok(page
        .items
        .iter()
        .zip(&page.meta_items)
        .filter_map(|(item, meta)| playlist_row(item, meta))
        .collect())
}

/// `None` for a folder marker, and for a playlist that is gone or hidden.
fn playlist_row(item: &Item, meta: &MetaItem) -> Option<PlaylistRow> {
    item.uri().strip_prefix("spotify:playlist:")?;
    if !matches!(meta.status_code(), 0 | 200) {
        return None;
    }
    Some(PlaylistRow {
        uri: item.uri().to_string(),
        name: meta.attributes.name().to_string(),
        total: u32::try_from(meta.length()).unwrap_or_default(),
    })
}

/// One page of a playlist's songs.
pub async fn playlist_tracks(
    session: &Session,
    uri: &str,
    offset: u32,
    limit: u32,
) -> Result<TrackPage> {
    let uri = SpotifyUri::from_uri(uri).context("playlist URI")?;
    let list = Playlist::get_range(session, &uri, offset as usize, limit as usize)
        .await
        .context("playlist")?;
    let rows = window(
        &list.contents.items,
        u32::try_from(list.contents.position).unwrap_or_default(),
        offset,
        limit,
    );
    let uris: Vec<SpotifyUri> = rows.iter().map(|row| row.id.clone()).collect();
    Ok(TrackPage {
        total: u32::try_from(list.length).unwrap_or_default(),
        offset,
        items: track_rows(session, &uris, offset).await?,
    })
}

/// The rows at `offset`, within rows that start at `position`: the offset
/// asked for, or zero should Spotify send the whole list.
fn window<T>(rows: &[T], position: u32, offset: u32, limit: u32) -> &[T] {
    let start = (offset.saturating_sub(position) as usize).min(rows.len());
    let end = start.saturating_add(limit as usize).min(rows.len());
    &rows[start..end]
}

/// Every liked song, the newest first.
pub async fn liked(session: &Session) -> Result<Vec<SpotifyUri>> {
    let mut found = Vec::new();
    let mut token = String::new();
    for _ in 0..COLLECTION_PAGES {
        let page = session
            .spclient()
            .get_collection_page("collection", &token, COLLECTION_PAGE)
            .await
            .context("liked songs")?;
        found.extend(
            page.items
                .iter()
                .filter(|item| !item.is_removed && item.uri.starts_with("spotify:track:"))
                .map(|item| (item.added_at, item.uri.clone())),
        );
        if page.next_page_token.is_empty() || page.next_page_token == token {
            break;
        }
        token = page.next_page_token;
    }
    found.sort_by_key(|(added_at, _)| std::cmp::Reverse(*added_at));
    Ok(found
        .iter()
        .filter_map(|(_, uri)| SpotifyUri::from_uri(uri).ok())
        .collect())
}

/// The context that plays the account's liked songs.
pub fn liked_context(username: &str) -> String {
    let mut name = String::new();
    for byte in username.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            name.push(byte as char);
        } else {
            name.push_str(&format!("%{byte:02X}"));
        }
    }
    format!("spotify:user:{name}:collection")
}

/// The songs of `uris`, numbered from `first`. Every row stays, named by its
/// URI when Spotify has no details for it, or the indices would move.
pub async fn track_rows(
    session: &Session,
    uris: &[SpotifyUri],
    first: u32,
) -> Result<Vec<TrackRow>> {
    let mut details = metadata(session, uris).await?;
    Ok(uris
        .iter()
        .zip(first..)
        .map(|(uri, index)| {
            let text = uri.to_uri();
            match details.get_mut(&text) {
                Some(row) => TrackRow {
                    index,
                    ..row.clone()
                },
                None => undescribed(uri, text, index),
            }
        })
        .collect())
}

fn undescribed(id: &SpotifyUri, uri: String, index: u32) -> TrackRow {
    let (title, artists) = match id {
        SpotifyUri::Local {
            track_title,
            artist,
            ..
        } => (track_title.clone(), artist.clone()),
        _ => ("—".to_string(), String::new()),
    };
    TrackRow {
        uri,
        index,
        title,
        artists,
        duration_ms: 0,
    }
}

async fn metadata(session: &Session, uris: &[SpotifyUri]) -> Result<HashMap<String, TrackRow>> {
    let request = batch(uris);
    if request.entity_request.is_empty() {
        return Ok(HashMap::new());
    }
    let response = session
        .spclient()
        .get_extended_metadata(request)
        .await
        .context("song details")?;
    answers(response)
}

fn batch(uris: &[SpotifyUri]) -> BatchedEntityRequest {
    let mut request = BatchedEntityRequest::new();
    let mut asked = std::collections::BTreeSet::new();
    for uri in uris {
        let kind = match uri {
            SpotifyUri::Track { .. } => ExtensionKind::TRACK_V4,
            SpotifyUri::Episode { .. } => ExtensionKind::EPISODE_V4,
            _ => continue,
        };
        let text = uri.to_uri();
        if !asked.insert(text.clone()) {
            continue;
        }
        request.entity_request.push(EntityRequest {
            entity_uri: text,
            query: vec![ExtensionQuery {
                extension_kind: EnumOrUnknown::new(kind),
                ..Default::default()
            }],
            ..Default::default()
        });
    }
    request
}

fn answers(response: BatchedExtensionResponse) -> Result<HashMap<String, TrackRow>> {
    let mut rows = HashMap::new();
    for array in response.extended_metadata {
        let provider = array.header.provider_error_status;
        if !matches!(provider, 0 | 200) {
            return Err(anyhow!("metadata provider answered {provider}"));
        }
        let Ok(kind) = array.extension_kind.enum_value() else {
            continue;
        };
        for data in array.extension_data {
            let Some(any) = data.extension_data.as_ref() else {
                continue;
            };
            if let Some(row) = described(kind, &data.entity_uri, &any.value) {
                rows.insert(data.entity_uri, row);
            }
        }
    }
    Ok(rows)
}

fn described(kind: ExtensionKind, uri: &str, bytes: &[u8]) -> Option<TrackRow> {
    let (title, artists, duration) = match kind {
        ExtensionKind::TRACK_V4 => {
            let track = TrackMessage::parse_from_bytes(bytes).ok()?;
            let artists: Vec<&str> = track.artist.iter().map(|artist| artist.name()).collect();
            (
                track.name().to_string(),
                artists.join(", "),
                track.duration(),
            )
        }
        ExtensionKind::EPISODE_V4 => {
            let episode = EpisodeMessage::parse_from_bytes(bytes).ok()?;
            (
                episode.name().to_string(),
                episode.show.name().to_string(),
                episode.duration(),
            )
        }
        _ => return None,
    };
    Some(TrackRow {
        uri: uri.to_string(),
        index: 0,
        title,
        artists,
        duration_ms: u32::try_from(duration).unwrap_or_default(),
    })
}

/// The file an image URL of Spotify's image host names.
pub fn image_id(url: &str) -> Option<FileId> {
    let hex = url.rsplit('/').next()?;
    if hex.len() != 40 || !hex.is_ascii() {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..20)
        .map(|at| u8::from_str_radix(&hex[at * 2..at * 2 + 2], 16).ok())
        .collect();
    Some(FileId::from_raw(&bytes?))
}

/// Whether a queue entry is a song, not one of Spotify's list markers.
pub fn playable(uri: &str) -> Option<SpotifyUri> {
    match SpotifyUri::from_uri(uri).ok()? {
        uri @ (SpotifyUri::Track { .. } | SpotifyUri::Episode { .. }) => Some(uri),
        _ => None,
    }
}

/// The id of a playlist URI, checked before it goes into a request.
pub fn is_playlist(uri: &str) -> bool {
    uri.strip_prefix("spotify:playlist:")
        .is_some_and(|id| SpotifyId::from_base62(id).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use librespot_protocol::playlist4_external::ListAttributes;

    fn row(uri: &str, name: &str, status: i32) -> (Item, MetaItem) {
        let mut item = Item::new();
        item.set_uri(uri.into());
        let mut attributes = ListAttributes::new();
        attributes.set_name(name.into());
        let mut meta = MetaItem::new();
        meta.attributes = protobuf::MessageField::some(attributes);
        meta.set_length(7);
        meta.set_status_code(status);
        (item, meta)
    }

    #[test]
    fn folders_and_gone_playlists_are_left_out() {
        let mut page = ListItems::new();
        for (item, meta) in [
            row("spotify:start-group:1:Folder", "", 0),
            row("spotify:playlist:37i9dQZF1DXcBWIGoYBM5M", "Ride", 200),
            row("spotify:playlist:37i9dQZF1DX0XUsuxWHRQd", "Gone", 404),
        ] {
            page.items.push(item);
            page.meta_items.push(meta);
        }
        let rows = playlist_rows(&page).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].name.as_str(), rows[0].total), ("Ride", 7));
    }

    #[test]
    fn rows_without_details_are_an_error() {
        let mut page = ListItems::new();
        page.items.push(Item::new());
        assert!(playlist_rows(&page).is_err());
    }

    #[test]
    fn a_window_starts_at_its_offset_in_a_whole_or_partial_answer() {
        let rows = [10, 11, 12, 13];
        assert_eq!(window(&rows, 10, 10, 2), [10, 11]);
        assert_eq!(window(&rows, 0, 2, 5), [12, 13]);
        assert!(window(&rows, 0, 9, 5).is_empty());
    }

    #[test]
    fn a_song_is_asked_for_once() {
        let uri = SpotifyUri::from_uri("spotify:track:4uLU6hMCjMI75M1A2tKUQC").unwrap();
        assert_eq!(batch(&[uri.clone(), uri]).entity_request.len(), 1);
    }

    #[test]
    fn the_liked_context_escapes_the_name() {
        assert_eq!(liked_context("a b"), "spotify:user:a%20b:collection");
        assert_eq!(liked_context("zoé"), "spotify:user:zo%C3%A9:collection");
    }

    #[test]
    fn only_image_urls_name_files() {
        let hex = "ab67616d00001e02ff9ca10b55ce82ae553c8228";
        let id = image_id(&format!("https://i.scdn.co/image/{hex}")).unwrap();
        assert_eq!(id.to_base16(), hex);
        assert!(image_id("https://example.com/../x").is_none());
    }

    #[test]
    fn queue_markers_are_not_songs() {
        assert!(playable("spotify:delimiter").is_none());
        assert!(playable("spotify:track:4uLU6hMCjMI75M1A2tKUQC").is_some());
    }
}
