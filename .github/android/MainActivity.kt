package com.diviora.psychoacoustics

import android.content.Intent
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.view.View
import android.webkit.JavascriptInterface
import android.webkit.WebView
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat

// Replaces the generated activity (CI copies this over it after `tauri android init`).
// The app is laid out between the status bar and the navigation bar on every phone, whatever
// its gesture / button navigation or display-cutout setting, so nothing is hidden behind them.
class MainActivity : TauriActivity() {
  private var web: WebView? = null
  @Volatile private var playing = false

  // The page reports whether something plays (music, a video or a link), so playback goes on
  // while the app is minimised or the screen is off.
  inner class Bridge {
    @JavascriptInterface
    fun setPlaying(on: Boolean) {
      runOnUiThread { updatePlaying(on) }
    }
  }

  override fun onWebViewCreate(webView: WebView) {
    web = webView
    webView.addJavascriptInterface(Bridge(), "DivioraAndroid")
  }

  private fun updatePlaying(on: Boolean) {
    if (on == playing) return
    playing = on
    val svc = Intent().setClassName(packageName, "com.diviora.apkinstaller.PlaybackService")
    try {
      if (on) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) startForegroundService(svc) else startService(svc)
      } else {
        stopService(svc)
      }
    } catch (_: Exception) { }
  }

  override fun onPause() {
    super.onPause() // pauses the page (and its media)
    if (playing) web?.onResume() // ... but keep playing in the background
  }

  override fun onStop() {
    super.onStop()
    if (playing) { web?.onResume(); web?.resumeTimers() }
  }

  override fun onDestroy() {
    updatePlaying(false)
    super.onDestroy()
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    val bg = Color.parseColor("#07080D")
    WindowCompat.setDecorFitsSystemWindows(window, false)
    @Suppress("DEPRECATION")
    run {
      window.statusBarColor = bg
      window.navigationBarColor = bg
    }
    WindowCompat.getInsetsController(window, window.decorView).apply {
      isAppearanceLightStatusBars = false
      isAppearanceLightNavigationBars = false
    }
    val content = findViewById<View>(android.R.id.content)
    content.setBackgroundColor(bg)
    ViewCompat.setOnApplyWindowInsetsListener(content) { v, insets ->
      val b = insets.getInsets(
        WindowInsetsCompat.Type.systemBars() or
          WindowInsetsCompat.Type.displayCutout() or
          WindowInsetsCompat.Type.ime()
      )
      v.setPadding(b.left, b.top, b.right, b.bottom)
      WindowInsetsCompat.CONSUMED
    }
  }
}
