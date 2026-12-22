package com.landc.xianhost_mobile

import android.net.Uri
import android.provider.OpenableColumns
import androidx.activity.result.contract.ActivityResultContracts
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.plugin.common.MethodChannel
import java.io.File

/**
 * 宿主壳平台侧：只做一件事 —— 用系统文档选择器选一个 .zip，复制到应用 cache，
 * 返回本地路径（Rust 的 install 只吃文件路径，content:// 不能直接传）。
 *
 * 通道：`landc.xianhost/file_picker`，方法 `pickZip`；取消回 null。
 */
class MainActivity : FlutterActivity() {
    private var pending: MethodChannel.Result? = null

    private val pickZip =
        registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri: Uri? ->
            val result = pending
            pending = null
            if (result == null) return@registerForActivityResult
            if (uri == null) {
                result.success(null)
                return@registerForActivityResult
            }
            try {
                val rawName = displayName(uri) ?: "plugin.zip"
                val safeName =
                    rawName.replace(Regex("[^A-Za-z0-9._-]"), "_").ifEmpty { "plugin.zip" }
                val name = if (safeName.endsWith(".zip")) safeName else "$safeName.zip"
                val dir = File(cacheDir, "picked").apply { mkdirs() }
                val out = File(dir, name)
                val input = contentResolver.openInputStream(uri)
                    ?: throw IllegalStateException("无法读取所选文件")
                input.use { src ->
                    out.outputStream().use { dst -> src.copyTo(dst) }
                }
                result.success(out.absolutePath)
            } catch (e: Exception) {
                result.error("PICK_FAILED", e.message ?: "复制所选文件失败", null)
            }
        }

    private fun displayName(uri: Uri): String? {
        contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
            ?.use { c ->
                if (c.moveToFirst()) {
                    val idx = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (idx >= 0) return c.getString(idx)
                }
            }
        return uri.lastPathSegment?.substringAfterLast('/')
    }

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        MethodChannel(flutterEngine.dartExecutor.binaryMessenger, "landc.xianhost/file_picker")
            .setMethodCallHandler { call, result ->
                when (call.method) {
                    "pickZip" -> {
                        if (pending != null) {
                            result.error("BUSY", "已经有一个文件选择框在打开", null)
                        } else {
                            pending = result
                            pickZip.launch(
                                arrayOf("application/zip", "application/octet-stream", "*/*")
                            )
                        }
                    }
                    else -> result.notImplemented()
                }
            }
    }
}
