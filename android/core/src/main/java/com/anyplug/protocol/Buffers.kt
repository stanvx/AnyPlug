package com.anyplug.protocol

import java.nio.Buffer
import java.nio.ByteBuffer

/*
 * Newer SDKs declare position(int), limit(int) and clear() on ByteBuffer
 * itself. Code compiled against those overloads fails with NoSuchMethodError
 * on Android 9 and older, so go through the Buffer base class.
 */

/** Expose exactly the bytes in [start, end) for the next read or write. */
internal fun ByteBuffer.window(start: Int, end: Int): ByteBuffer {
    val base: Buffer = this
    base.clear()
    base.limit(end)
    base.position(start)
    return this
}
