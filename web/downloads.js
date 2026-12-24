// Linked files use the same authenticated chat API on every transport.
// Only the bounded compatibility paths collect more than one chunk.
const MiB = 1024 * 1024;
export const chunkSize = 384 * 1024;
const legacyLimit = 25 * MiB;
const browserLimit = 128 * MiB;

export function fileSize(bytes) {
  if (bytes < 1024) return bytes + (bytes === 1 ? " byte" : " bytes");
  if (bytes < MiB) return Math.ceil(bytes / 1024) + " KiB";
  if (bytes < 1024 * MiB) return (bytes / MiB).toFixed(1) + " MiB";
  return (bytes / (1024 * MiB)).toFixed(2) + " GiB";
}

export function checkFile(info) {
  if (!info?.name || !info.revision || typeof info.data !== "string" ||
      !Number.isSafeInteger(info.size) || info.size < 0) throw Error("Update the ACE host to open linked files.");
  if (info.size > 2048 * MiB) throw Error("File exceeds the 2 GiB download limit.");
  if (window.AceNative?.beginFileSave) return;
  if (window.AceNative?.saveFile && info.size > legacyLimit)
    throw Error("Update the ACE Android app to save files over 25 MiB.");
  if (info.size > browserLimit && (window.AceNative || !window.showSaveFilePicker))
    throw Error("For files over 128 MiB, use the updated Android app or a desktop browser with a file picker.");
}

function browserDownload(file) {
  const link = document.createElement("a");
  link.href = URL.createObjectURL(file);
  link.download = file.name;
  link.click();
  setTimeout(() => URL.revokeObjectURL(link.href), 30000);
}

async function destination({ name, size }) {
  const native = window.AceNative;
  if (native?.beginFileSave) {
    const id = await native.beginFileSave(name, size);
    if (!id) throw Error("Could not start download. Check free space and try again.");
    return {
      async write(data, offset) {
        if (!(await native.appendFileChunk(id, offset, data))) throw Error("Download failed. Check free space and try again.");
      },
      async finish() {
        if (!(await native.finishFileSave(id))) throw Error("Could not save file. Try again.");
        return "Choose where to save the file.";
      },
      abort: () => native.cancelFileSave(id),
    };
  }
  if (!native && size > legacyLimit && window.showSaveFilePicker) {
    // Open during the tap, before awaiting any network requests.
    const handle = await window.showSaveFilePicker({ suggestedName: name });
    const stream = await handle.createWritable();
    return {
      write: data => stream.write(decodeBase64Bytes(data)),
      async finish() {
        await stream.close();
        return "File saved.";
      },
      abort: () => stream.abort(),
    };
  }

  const parts = [];
  if (native?.saveFile) {
    // Older Android WebViews only accept one base64 string, capped above.
    return {
      write: data => parts.push(data),
      finish() {
        native.saveFile(name, parts.join(""));
        return "Choose where to save the file.";
      },
    };
  }
  return {
    write: data => parts.push(new Blob([decodeBase64Bytes(data)])),
    finish() {
      const file = new File(parts, name, { type: "application/octet-stream" });
      if (native) {
        if (!navigator.canShare?.({ files: [file] })) throw Error("Open ACE in a browser to save this file.");
        // Sharing requires a fresh tap after a long transfer.
        return () => navigator.share({ files: [file] });
      }
      browserDownload(file);
      return "Sent to browser downloads.";
    },
  };
}

// Preview and save must agree on the exact file revision and chunk boundaries.
export async function* fileChunks(info, read, signal) {
  let offset = 0;
  while (offset < info.size) {
    signal.throwIfAborted();
    const part = !offset && info.data ? info : await read(offset);
    signal.throwIfAborted();
    if (part?.revision !== info.revision || part.size !== info.size || part.name !== info.name)
      throw Error("The file changed. Reopen the link.");
    // Older hosts don't echo the offset. Require it when the host supports it.
    if ((info.offset !== undefined && part.offset !== offset) ||
        typeof part.data !== "string" || part.data.length > chunkSize / 3 * 4)
      throw Error("Invalid file chunk. Reopen the link.");
    // Android decodes on the bridge thread. Check the exact length
    // without making a second binary copy in the WebView.
    const length = Math.min(chunkSize, info.size - offset);
    const padding = part.data.endsWith("==") ? 2 : part.data.endsWith("=") ? 1 : 0;
    if (part.data.length % 4 || part.data.length / 4 * 3 - padding !== length)
      throw Error("Incomplete file. Reopen the link.");
    yield { data: part.data, offset, length };
    offset += length;
  }
}

export async function downloadFile(info, read, progress, signal) {
  checkFile(info);
  const sink = await destination(info);
  // Release the partial file even if a network read is still pending.
  let aborted = false;
  const abort = async () => {
    if (aborted) return;
    aborted = true;
    try { await sink.abort?.(); } catch {} // Preserve the original error.
  };
  signal.addEventListener("abort", abort, { once: true });
  try {
    for await (const { data, offset, length } of fileChunks(info, read, signal)) {
      await sink.write(data, offset);
      progress(offset + length);
    }
    signal.throwIfAborted();
    return await sink.finish();
  } catch (error) {
    await abort();
    throw error;
  } finally {
    signal.removeEventListener("abort", abort);
  }
}

export function decodeBase64Bytes(b64) {
  const bin = atob(b64);
  const bytes = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
  return bytes;
}
