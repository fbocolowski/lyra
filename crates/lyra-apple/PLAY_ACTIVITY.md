# Apple Music listening history

Lyra reads Home from recommendations and `GET /v1/me/recent/played` in
[src/lib.rs](src/lib.rs). Playing a stream through FairPlay alone never sent a
listening event. The following describes client behavior, not a supported
Apple Music API contract or evidence of server acceptance.

## Confirmed in Apple's client

The public [MusicKit JS v3 bundle](https://js-cdn.music.apple.com/musickit/v3/musickit.js)
inspected for this change had SHA-256
`865b9686d1f5e13aebbf15f43d452cd2b88f1f2989a9f2538242b621b5f143ee`.
Search for `MPAFTracker`, `generateItemDescriptorForPAF`, `buildPlayActivityData`,
`PlayActivitySender` and `toTimeMeasuredData`.

1. The sender posts JSON to `https://universal-activity-service.itunes.apple.com/play`.
   Its default envelope is `{"client_id":"JSCLIENT","event_type":"JSPLAY","data":[…]}`.
   It accepts one or several records. Headers include `Authorization: Bearer <developer token>`,
   `media-user-token` and `Content-Type: application/json`. The records also carry
   `developer-token`, `user-token` and the storefront country code in `store-front`.
2. A song uses `type=1`, audio `media-type=0` and MusicKit `source-type=10`.
   `event-type` is 1 for start or resume and 0 for end. End reasons include
   other (1), forward skip (2), manual pause or stop (3), natural end (7),
   scrub begin and end (12 and 13), backward skip (14) and application exit
   (17). Each event gets a UUID in `persistent-id`.
3. `start-position-in-milliseconds`, `end-position-in-milliseconds` and
   `media-duration-in-milliseconds` describe the media timeline. The sender
   replaces the event timestamp with its age at submission in
   `milliseconds-since-play`. The UTC offset is in seconds.
4. `ids.subscription-adam-id` identifies catalog content. A library song can
   carry `cloud-id` and its catalog match. `reporting-adam-id` is gated by
   `allowReportingId`, off by default. A cloud-only item has no subscription ID.
5. The separate `container-type` and `container-ids` describe the source.
   Radio (1) uses `station-id` and a numeric `station-personalized-id` for
   numeric `st.` stations. Playlist (2) uses `global-playlist-id` or library
   `universal-library-id`. Album (3) uses `album-adam-id` or `cloud-album-id`.
   Artist (4) has no artist ID field in this builder.

## Other implementations and limits

[amcore-hiro-go v1.8.0](https://github.com/SyngUp/amcore-hiro-go/blob/v1.8.0/activity/activity.go)
uses catalog song IDs, the same envelope, a pair of scrub events, and explicit
Origin and Referer headers. [Orchard](https://github.com/SFG5453/Orchard/blob/main/providers/apple-music/src/playActivity.js)
reports catalog starts and ends with the same envelope but uses
`X-Apple-Music-User-Token`. The Orchard file header specifies AGPL-3.0-or-later.
Lyra follows Apple's sender for this header.
`Origin: https://music.apple.com` follows the web player context. Whether
the service requires that origin is unverified.

Lyra's [Android bindings](../lyra-fairplay/src/android/apple.rs) and
[client](../lyra-fairplay/src/android/client.rs) expose account, lease,
asset, key and decryption calls. They expose no play reporter. This says
nothing about unused private symbols. This change adds no Apple binaries.

## Lyra choices and unverified behavior

- [Track mapping](src/map.rs) prefers the current numeric `reportingId` for
  reissues. Lyra uses that playable ID as the subscription ID and retains
  the library `i.` identity. On a live account, play the same library reissue
  with distinct IDs in both clients and compare Recently Played attribution
  for Lyra's `subscription-adam-id=reportingId` against MusicKit's
  `subscription-adam-id=catalogId` and optional `reporting-adam-id=reportingId`.
  Uploads use only `cloud-id`. Station tracks
  report the actual song with station context. Live streams are unsupported.
  Crediting those cases, artist grouping, and album fallback for search
  results need live verification. Lyra supplies its own build and user agent
  fields and uses default mode and start hint values.
- Lyra holds events until 30 seconds of distinct audio or half a shorter song.
  The threshold, 20-record batch limit, and 14-day, 1,000-record queue are
  local choices. A 2xx response triggers a Home refresh on the next visit.
  It cannot guarantee when Apple will show a play or count it for Replay.
- Tested on a live account on 2026-12-18: Apple answered 200 with `{}`, and
  `GET /v1/me/recent/played` listed the album within seconds. The Recently
  Played shelf inside `/v1/me/recommendations` did not change until Apple
  rebuilt the feed at its `nextUpdateDate`, minutes later. Home therefore
  always fills that shelf from the live endpoint.
- [Apple's recommendations guide](https://support.apple.com/guide/iphone/iph2b1748696/ios)
  and [Replay guide](https://support.apple.com/109356) describe Use Listening
  History per device. Lyra has its own default-on switch. It does not read
  or change another client's setting. Disabling it or signing out forgets
  pending events. It cannot recall a request already sent. A changed media
  token also discards pending events, even if the account is the same.
  The private queue file stores event data and a token fingerprint. Only
  the HTTP worker attaches credentials.
