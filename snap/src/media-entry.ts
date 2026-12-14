// The video and sound transcoder the browser uses before a file goes on the
// chain (crates/qwill/web/media.js loads it only when someone picks a video).
// `npm run build:media` bundles Mediabunny (MPL-2.0, unmodified) into
// crates/qwill/web/vendor/mediabunny.js.

export {
  ALL_FORMATS,
  BlobSource,
  BufferTarget,
  Conversion,
  Input,
  Output,
  QUALITY_HIGH,
  QUALITY_MEDIUM,
  WebMOutputFormat,
  getFirstEncodableAudioCodec,
  getFirstEncodableVideoCodec,
} from 'mediabunny';
