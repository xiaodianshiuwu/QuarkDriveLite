package cn.quarkdrive.lite.bridge

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject

class QuarkApiException(
    val code: String,
    override val message: String,
    val httpStatus: Int? = null,
    val bizCode: Long? = null,
) : Exception(message)

object QuarkNativeBridge {
    @Volatile
    private var libraryLoaded = false

    private fun ensureLibraryLoaded() {
        if (!libraryLoaded) {
            synchronized(this) {
                if (!libraryLoaded) {
                    System.loadLibrary("quark_android")
                    libraryLoaded = true
                }
            }
        }
    }

    @JvmStatic
    private external fun nativeInit(profileDir: String, downloadDir: String, cacheDir: String): String

    @JvmStatic
    private external fun nativeCall(method: String, paramsJson: String): String

    @JvmStatic
    private external fun nativeShutdown(): String

    suspend fun init(profileDir: String, downloadDir: String, cacheDir: String): JSONObject =
        withContext(Dispatchers.IO) {
            ensureLibraryLoaded()
            unwrapObject(nativeInit(profileDir, downloadDir, cacheDir))
        }

    suspend fun callObject(method: String, params: JSONObject? = null): JSONObject =
        withContext(Dispatchers.IO) {
            ensureLibraryLoaded()
            unwrapObject(nativeCall(method, params?.toString() ?: "null"))
        }

    suspend fun callArray(method: String, params: JSONObject? = null): JSONArray =
        withContext(Dispatchers.IO) {
            ensureLibraryLoaded()
            unwrapArray(nativeCall(method, params?.toString() ?: "null"))
        }

    suspend fun callAny(method: String, params: JSONObject? = null): Any? =
        withContext(Dispatchers.IO) {
            ensureLibraryLoaded()
            unwrapAny(nativeCall(method, params?.toString() ?: "null"))
        }

    suspend fun shutdown() = withContext(Dispatchers.IO) {
        if (libraryLoaded) {
            runCatching { nativeShutdown() }
        }
    }

    internal fun unwrapAny(rawJson: String): Any? {
        val envelope = JSONObject(rawJson)
        if (!envelope.optBoolean("ok", false)) {
            val err = envelope.optJSONObject("error")
            val code = err?.optString("code").orEmpty().ifBlank { "INTERNAL" }
            val msg = err?.optString("message").orEmpty().ifBlank { "未知错误" }
            val httpStatus = err?.optInt("httpStatus", -1)?.takeIf { it > 0 }
            val bizCode = if (err != null && err.has("bizCode") && !err.isNull("bizCode")) err.optLong("bizCode") else null
            throw QuarkApiException(code, msg, httpStatus, bizCode)
        }
        return if (envelope.isNull("result")) null else envelope.get("result")
    }

    private fun unwrapObject(rawJson: String): JSONObject {
        val result = unwrapAny(rawJson)
        return when (result) {
            is JSONObject -> result
            null -> JSONObject()
            else -> JSONObject().put("value", result)
        }
    }

    private fun unwrapArray(rawJson: String): JSONArray {
        val result = unwrapAny(rawJson)
        return when (result) {
            is JSONArray -> result
            null -> JSONArray()
            else -> JSONArray().put(result)
        }
    }
}
