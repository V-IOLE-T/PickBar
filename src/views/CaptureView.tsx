import { useEffect, useRef, useState } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { FileText, Languages, Lightbulb, X } from 'lucide-react'
import {
  AppConfig,
  CAPTURE_DEFAULT_ACTIONS,
  CaptureDefaultAction,
  ScreenCaptureSession
} from '../types'

interface Rect {
  x: number
  y: number
  w: number
  h: number
}

export function CaptureView() {
  const [session, setSession] = useState<ScreenCaptureSession | null>(null)
  const [dragging, setDragging] = useState(false)
  const [rect, setRect] = useState<Rect | null>(null)
  const [submitting, setSubmitting] = useState(false)
  // "choose" = show the action bar after selection (original behavior);
  // any ocr_* value = auto-run that action as soon as the drag is released.
  const [defaultAction, setDefaultAction] = useState<CaptureDefaultAction>('choose')

  const startRef = useRef<{ x: number; y: number } | null>(null)
  const shownRef = useRef(false)
  const submittingRef = useRef(false)

  const revealWindowOnce = () => {
    if (shownRef.current) return
    shownRef.current = true
    void invoke('show_capture_window')
  }

  // On macOS the overlay window sits on screen fully transparent until this
  // fires. Wait until the screenshot is decoded AND composited into a real
  // frame before revealing it: revealing any earlier shows an empty window,
  // which is the full-screen "flash" when entering the OCR overlay. Other
  // platforms show a hidden window on reveal (rAF is throttled while hidden),
  // so they keep the original immediate reveal.
  const revealAfterPaint = (img: HTMLImageElement) => {
    if (!/Mac/i.test(navigator.userAgent)) {
      revealWindowOnce()
      return
    }
    const afterPaint = () => {
      requestAnimationFrame(() => {
        requestAnimationFrame(() => {
          // One more beat so the compositor presents the frame with the image.
          setTimeout(revealWindowOnce, 32)
        })
      })
    }
    if (typeof img.decode === 'function') {
      img.decode().then(afterPaint, afterPaint)
    } else {
      afterPaint()
    }
  }

  useEffect(() => {
    document.body.className = 'view-capture'
    invoke<ScreenCaptureSession | null>('get_capture_session').then((sess) => {
      if (!sess) {
        void invoke('cancel_screen_capture')
        return
      }
      setSession(sess)
    })
    invoke<AppConfig>('get_config')
      .then((cfg) => {
        if (cfg.captureDefaultAction) setDefaultAction(cfg.captureDefaultAction)
      })
      .catch(() => {})

    // Safety net: ensure overlay becomes visible even if img load never fires
    const fallbackTimer = setTimeout(
      revealWindowOnce,
      /Mac/i.test(navigator.userAgent) ? 1500 : 220
    )

    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault()
        void invoke('cancel_screen_capture')
      }
    }
    window.addEventListener('keydown', onKey)
    return () => {
      clearTimeout(fallbackTimer)
      window.removeEventListener('keydown', onKey)
    }
  }, [])

  const submitAction = async (
    action: 'ocr_translate' | 'ocr_extract' | 'ocr_explain',
    targetRect?: Rect
  ) => {
    const r = targetRect ?? rect
    if (!session || !r || r.w < 8 || r.h < 8 || submittingRef.current) return
    submittingRef.current = true
    setSubmitting(true)
    const vw = Math.max(window.innerWidth, 1)
    const vh = Math.max(window.innerHeight, 1)
    const scaleX = session.width / vw
    const scaleY = session.height / vh

    const px = Math.max(0, Math.round(r.x * scaleX))
    const py = Math.max(0, Math.round(r.y * scaleY))
    const pw = Math.max(4, Math.round(r.w * scaleX))
    const ph = Math.max(4, Math.round(r.h * scaleY))
    // On macOS, position_near_cursor and session.originX/Y/menuInset are in logical points,
    // whereas on Windows they are in physical virtual-desktop pixels.
    const isMac = /Mac/i.test(navigator.userAgent)
    const anchorX = isMac
      ? session.originX + Math.round(r.x + r.w / 2)
      : session.originX + Math.round((r.x + r.w / 2) * scaleX)
    const anchorY = isMac
      ? session.originY + (session.menuInset ?? 0) + Math.round(r.y + r.h)
      : session.originY + Math.round((r.y + r.h) * scaleY)

    try {
      await invoke('submit_screen_capture', {
        x: px,
        y: py,
        width: pw,
        height: ph,
        action,
        anchorX,
        anchorY
      })
    } catch {
      void invoke('cancel_screen_capture')
    }
  }

  // Auto mode: as soon as a valid region is selected (drag released), run the
  // configured default action right away instead of waiting for a bar click.
  useEffect(() => {
    if (defaultAction === 'choose' || dragging || !session || submitting) return
    if (!rect || rect.w < 8 || rect.h < 8) return
    void submitAction(defaultAction, rect)
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [defaultAction, dragging, session, submitting, rect])

  useEffect(() => {
    const onEnter = (e: KeyboardEvent) => {
      if (e.key === 'Enter' && rect && !dragging && rect.w >= 8 && rect.h >= 8) {
        e.preventDefault()
        void submitAction('ocr_translate')
      }
    }
    window.addEventListener('keydown', onEnter)
    return () => window.removeEventListener('keydown', onEnter)
  }, [rect, dragging, session, submitting])

  const handleMouseDown = (e: React.MouseEvent<HTMLDivElement>) => {
    if (e.button === 2) {
      e.preventDefault()
      void invoke('cancel_screen_capture')
      return
    }
    if (e.button !== 0) return
    if ((e.target as HTMLElement).closest('.capture-action-bar')) return

    startRef.current = { x: e.clientX, y: e.clientY }
    setDragging(true)
    setRect({ x: e.clientX, y: e.clientY, w: 0, h: 0 })
  }

  const handleMouseMove = (e: React.MouseEvent<HTMLDivElement>) => {
    if (!dragging || !startRef.current) return
    const sx = startRef.current.x
    const sy = startRef.current.y
    const x = Math.min(sx, e.clientX)
    const y = Math.min(sy, e.clientY)
    const w = Math.abs(e.clientX - sx)
    const h = Math.abs(e.clientY - sy)
    setRect({ x, y, w, h })
  }

  const handleMouseUp = (e: React.MouseEvent<HTMLDivElement>) => {
    if (!dragging) return
    setDragging(false)
    const start = startRef.current
    startRef.current = null
    if (!start) return
    const x = Math.min(start.x, e.clientX)
    const y = Math.min(start.y, e.clientY)
    const w = Math.abs(e.clientX - start.x)
    const h = Math.abs(e.clientY - start.y)
    if (w < 8 || h < 8) {
      setRect(null)
      return
    }
    setRect({ x, y, w, h })
  }

  const hasSelection = Boolean(rect && rect.w >= 8 && rect.h >= 8)
  const autoMode = defaultAction !== 'choose'
  const autoHint =
    CAPTURE_DEFAULT_ACTIONS.find((a) => a.id === defaultAction)?.hint ?? ''

  // Compute action bar position cleanly inside viewport
  let barLeft = 0
  let barTop = 0
  if (rect && hasSelection) {
    const barW = 308
    const barH = 42
    barLeft = Math.min(
      Math.max(12, rect.x + rect.w - barW),
      Math.max(12, window.innerWidth - barW - 12)
    )
    const belowY = rect.y + rect.h + 10
    barTop =
      belowY + barH < window.innerHeight - 12
        ? belowY
        : Math.max(12, rect.y - barH - 10)
  }

  return (
    <div
      className="capture-overlay"
      onMouseDown={handleMouseDown}
      onMouseMove={handleMouseMove}
      onMouseUp={handleMouseUp}
      onContextMenu={(e) => {
        e.preventDefault()
        void invoke('cancel_screen_capture')
      }}
    >
      {session && (
        <img
          src={session.previewUrl}
          alt=""
          className="capture-bg"
          draggable={false}
          onLoad={(e) => revealAfterPaint(e.currentTarget)}
        />
      )}

      {!hasSelection && <div className="capture-dim-full" />}

      {!hasSelection && (
        <div className="capture-guide-pill">
          {autoMode
            ? `拖拽框选图片或文字区域 · 松手后自动${autoHint} · 右键或 Esc 取消`
            : '拖拽框选图片或文字区域 · 豆包原生识图翻译 / OCR · 右键或 Esc 取消'}
        </div>
      )}

      {rect && (rect.w > 1 || rect.h > 1) && (
        <div
          className="capture-marquee"
          style={{
            left: rect.x,
            top: rect.y,
            width: rect.w,
            height: rect.h
          }}
          onDoubleClick={() => void submitAction('ocr_translate')}
        >
          <div className="capture-size-badge">
            {Math.round(rect.w)} × {Math.round(rect.h)}
          </div>
        </div>
      )}

      {hasSelection && !dragging && !autoMode && (
        <div
          className="capture-action-bar"
          style={{ left: barLeft, top: barTop }}
          onMouseDown={(e) => e.stopPropagation()}
        >
          <button
            type="button"
            className="toolbar-btn featured"
            disabled={submitting}
            onClick={() => void submitAction('ocr_translate')}
            title="识别图中文字并翻译 (Enter)"
          >
            <Languages size={14} />
            <span>识图翻译</span>
          </button>
          <button
            type="button"
            className="toolbar-btn"
            disabled={submitting}
            onClick={() => void submitAction('ocr_extract')}
            title="精准提取图中全部文字 (OCR)"
          >
            <FileText size={14} />
            <span>提取文字</span>
          </button>
          <button
            type="button"
            className="toolbar-btn"
            disabled={submitting}
            onClick={() => void submitAction('ocr_explain')}
            title="解释图中内容、公式、代码或图表"
          >
            <Lightbulb size={14} />
            <span>解释内容</span>
          </button>
          <span className="toolbar-divider" />
          <button
            type="button"
            className="toolbar-close"
            onClick={() => void invoke('cancel_screen_capture')}
            title="取消 (Esc)"
          >
            <X size={14} />
          </button>
        </div>
      )}
    </div>
  )
}
