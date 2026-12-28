import { useEffect, useRef, useState } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'
type ResizeDirection = Parameters<ReturnType<typeof getCurrentWindow>['startResizeDragging']>[0]
import {
  ArrowDown,
  ArrowUp,
  Check,
  ChevronDown,
  ChevronUp,
  Clock,
  Copy,
  Image as ImageIcon,
  Loader2,
  Pin,
  QrCode,
  Replace,
  RotateCcw,
  ScanText,
  Send,
  Settings,
  ShieldAlert,
  Star,
  Volume2,
  VolumeX,
  X
} from 'lucide-react'
import { SimpleMarkdown } from '../lib/markdown'
import { speakText, stopSpeaking } from '../lib/speech'
import {
  ChatTurn,
  HistoryItem,
  ResultOpenPayload,
  StreamEventPayload,
  TARGET_LANGUAGES,
  applyResolvedTheme
} from '../types'

const IS_MAC = typeof navigator !== 'undefined' && /Mac/.test(navigator.userAgent)

const TEXT_TABS = [
  { id: 'translate', label: '翻译' },
  { id: 'explain', label: '解释' },
  { id: 'summarize', label: '总结' },
  { id: 'search', label: '搜索' },
  { id: 'polish', label: '润色' }
]

const VISION_TABS = [
  { id: 'ocr_translate', label: '识图翻译' },
  { id: 'ocr_extract', label: '提取文字' },
  { id: 'ocr_explain', label: '解释图片' }
]

const ACTION_TITLE: Record<string, string> = {
  translate: '初始翻译',
  explain: '初始解释',
  summarize: '初始总结',
  search: '初始搜索',
  polish: '初始润色',
  ocr_translate: '识图翻译',
  ocr_extract: '提取文字',
  ocr_explain: '解释图片'
}

const RESIZE_HANDLES: { dir: ResizeDirection; className: string }[] = [
  { dir: 'North', className: 'resize-handle resize-n' },
  { dir: 'South', className: 'resize-handle resize-s' },
  { dir: 'East', className: 'resize-handle resize-e' },
  { dir: 'West', className: 'resize-handle resize-w' },
  { dir: 'NorthWest', className: 'resize-handle resize-nw' },
  { dir: 'NorthEast', className: 'resize-handle resize-ne' },
  { dir: 'SouthWest', className: 'resize-handle resize-sw' },
  { dir: 'SouthEast', className: 'resize-handle resize-se' }
]

const CHANNEL_LABEL: Record<string, string> = {
  doubao_http: '豆包直连流式 · 0 后台浏览器',
  doubao_vision: '豆包原生识图 · 0 后台浏览器',
  doubao_webview: '豆包按需通道 · 闲置 90s 释放',
  bilibili: '哔哩翻译 · Index-Translate',
  cache: '本地热词缓存 · 0ms 秒出',
  history: '本地查词历史',
  openai: '自定义 OpenAI API',
  doubao: '豆包账号'
}

interface ConversationEntry {
  id: string
  /** `null` for Turn 0 (initial action); user's follow-up prompt for Turn 1..N */
  question: string | null
  title: string
  answer: string
  streaming: boolean
  statusHint: string
  errorInfo: { code: string; message: string } | null
  channel: string
}

interface PendingFollowupMeta {
  question: string
  replaceTurnId: string | null
}

export function ResultView() {
  const [session, setSession] = useState<ResultOpenPayload | null>(null)
  const [inputDraft, setInputDraft] = useState('')
  const [turns, setTurns] = useState<ConversationEntry[]>([])
  const [channel, setChannel] = useState('')
  const [conversationId, setConversationId] = useState<string | null>(null)
  const [speakingKey, setSpeakingKey] = useState<string | null>(null)
  const [speakingLoadingKey, setSpeakingLoadingKey] = useState<string | null>(null)
  const [pinned, setPinned] = useState(false)
  const [sourceExpanded, setSourceExpanded] = useState(false)
  const [thumbExpanded, setThumbExpanded] = useState(false)
  const [copiedKey, setCopiedKey] = useState<string | null>(null)
  const [followup, setFollowup] = useState('')
  const [showJumpBottom, setShowJumpBottom] = useState(false)
  const [showJumpTop, setShowJumpTop] = useState(false)

  // Inline quick history drawer
  const [historyOpen, setHistoryOpen] = useState(false)
  const [historyItems, setHistoryItems] = useState<HistoryItem[]>([])

  const activeReqRef = useRef<string>('')
  const pendingFollowupRef = useRef<PendingFollowupMeta | null>(null)
  const stickToBottomRef = useRef<boolean>(true)
  const headerRef = useRef<HTMLDivElement>(null)
  const bodyRef = useRef<HTMLDivElement>(null)
  const inputRef = useRef<HTMLTextAreaElement>(null)
  const historyOpenRef = useRef(false)
  const pinSeqRef = useRef(0)
  const turnsCountRef = useRef(0)

  useEffect(() => {
    turnsCountRef.current = turns.length
  }, [turns.length])

  const updateScrollIndicators = () => {
    const el = bodyRef.current
    if (!el) return
    const distFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight
    stickToBottomRef.current = distFromBottom <= 44
    const multi = turnsCountRef.current > 1
    setShowJumpBottom(multi && distFromBottom > 72)
    setShowJumpTop(multi && el.scrollTop > 120)
  }

  const scrollToBottom = (smooth = false) => {
    const el = bodyRef.current
    if (!el) return
    stickToBottomRef.current = true
    el.scrollTo({
      top: el.scrollHeight,
      behavior: smooth ? 'smooth' : 'auto'
    })
    setShowJumpBottom(false)
  }

  const scrollToTop = () => {
    const el = bodyRef.current
    if (!el) return
    stickToBottomRef.current = false
    el.scrollTo({ top: 0, behavior: 'smooth' })
  }

  const handleResizeMouseDown = (dir: ResizeDirection) => (e: React.MouseEvent) => {
    if (e.button !== 0) return
    e.preventDefault()
    e.stopPropagation()
    void getCurrentWindow().startResizeDragging(dir)
  }

  const refreshHistory = async () => {
    const items = await invoke<HistoryItem[]>('list_history', { limit: 30 })
    setHistoryItems(items)
  }

  useEffect(() => {
    historyOpenRef.current = historyOpen
  }, [historyOpen])

  const closeResultWindow = () => {
    pinSeqRef.current += 1
    stopSpeaking()
    setSpeakingKey(null)
    setSpeakingLoadingKey(null)
    setPinned(false)
    void invoke('hide_result_window')
  }

  useEffect(() => {
    document.body.className = 'view-transparent'
    invoke<string>('get_effective_theme').then(applyResolvedTheme)

    const unTheme = listen<string>('theme:resolved', (ev) => applyResolvedTheme(ev.payload))
    const unOpen = listen<ResultOpenPayload>('result:open', (ev) => {
      const payload = ev.payload
      activeReqRef.current = payload.requestId
      stopSpeaking()
      setSpeakingKey(null)
      setSpeakingLoadingKey(null)
      pinSeqRef.current += 1
      setPinned(Boolean(payload.pinned))
      setSession(payload)
      setHistoryOpen(false)

      if (payload.isFollowup) {
        const meta = pendingFollowupRef.current
        pendingFollowupRef.current = null
        stickToBottomRef.current = true
        setTurns((prev) => {
          if (meta?.replaceTurnId) {
            const idx = prev.findIndex((t) => t.id === meta.replaceTurnId)
            if (idx !== -1) {
              const copy = [...prev]
              copy[idx] = {
                ...copy[idx],
                id: payload.requestId,
                question: meta.question,
                answer: '',
                streaming: true,
                statusHint: '',
                errorInfo: null
              }
              return copy
            }
          }
          const followupIdx = prev.filter((t) => t.question !== null).length + 1
          return [
            ...prev,
            {
              id: payload.requestId,
              question: meta?.question || '继续追问',
              title: `回答 #${followupIdx}`,
              answer: '',
              streaming: true,
              statusHint: '',
              errorInfo: null,
              channel: ''
            }
          ]
        })
        requestAnimationFrame(() => scrollToBottom(true))
        return
      }

      pendingFollowupRef.current = null
      setSourceExpanded(false)
      setThumbExpanded(false)
      setFollowup('')
      setConversationId(null)
      setChannel('')
      setShowJumpBottom(false)
      setShowJumpTop(false)
      stickToBottomRef.current = true

      const isEmptyQuickInput = payload.mode === 'input' && !payload.text.trim()
      if (isEmptyQuickInput) {
        setTurns([])
      } else {
        setTurns([
          {
            id: payload.requestId,
            question: null,
            title: ACTION_TITLE[payload.action] || '初始结果',
            answer: '',
            streaming: true,
            statusHint: '',
            errorInfo: null,
            channel: ''
          }
        ])
      }

      if (payload.mode === 'input') {
        setInputDraft(payload.text || '')
        if (isEmptyQuickInput) {
          setTimeout(() => inputRef.current?.focus(), 40)
        }
      }
      requestAnimationFrame(() => {
        if (bodyRef.current) bodyRef.current.scrollTop = 0
      })
    })

    const unPinned = listen<boolean>('result:pinned', (ev) => {
      pinSeqRef.current += 1
      setPinned(Boolean(ev.payload))
    })

    const unBlur = listen('result:blur-inputs', () => {
      if (document.activeElement instanceof HTMLElement) {
        document.activeElement.blur()
      }
    })

    const unStream = listen<StreamEventPayload>('ai:stream', (ev) => {
      const p = ev.payload
      if (p.channel && p.requestId === activeReqRef.current) {
        setChannel(p.channel)
      }
      if (p.kind === 'done' && p.conversationId && p.requestId === activeReqRef.current) {
        setConversationId(p.conversationId)
      }

      setTurns((prev) => {
        const idx = prev.findIndex((t) => t.id === p.requestId)
        if (idx === -1) return prev
        const cur = prev[idx]
        let next = cur

        if (p.kind === 'start') {
          next = {
            ...cur,
            streaming: true,
            errorInfo: null,
            channel: p.channel || cur.channel
          }
        } else if (p.kind === 'status' && p.text) {
          next = {
            ...cur,
            statusHint: p.text,
            channel: p.channel || cur.channel
          }
        } else if (p.kind === 'delta' && p.text) {
          next = {
            ...cur,
            statusHint: '',
            answer: cur.answer + p.text,
            channel: p.channel || cur.channel
          }
        } else if (p.kind === 'done') {
          next = {
            ...cur,
            streaming: false,
            statusHint: '',
            channel: p.channel || cur.channel
          }
        } else if (p.kind === 'error') {
          next = {
            ...cur,
            streaming: false,
            statusHint: '',
            channel: p.channel || cur.channel,
            errorInfo: {
              code: p.errorCode || 'api_error',
              message: p.error || '请求失败'
            }
          }
        }

        if (next === cur) return prev
        const out = [...prev]
        out[idx] = next
        return out
      })
    })

    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (historyOpenRef.current) {
          setHistoryOpen(false)
          return
        }
        closeResultWindow()
      }
    }
    window.addEventListener('keydown', onKey)

    return () => {
      unTheme.then((f) => f())
      unOpen.then((f) => f())
      unPinned.then((f) => f())
      unBlur.then((f) => f())
      unStream.then((f) => f())
      window.removeEventListener('keydown', onKey)
    }
  }, [])

  const anyStreaming = turns.some((t) => t.streaming)
  const latestTurn = turns.length > 0 ? turns[turns.length - 1] : null
  const latestAnswer = latestTurn?.answer ?? ''

  // Only auto-follow the bottom during streaming if the user hasn't scrolled up to read earlier turns
  useEffect(() => {
    const el = bodyRef.current
    if (!el) return
    if (anyStreaming && stickToBottomRef.current) {
      el.scrollTop = el.scrollHeight
    }
    updateScrollIndicators()
  }, [turns, anyStreaming])

  const isVision = session?.mode === 'vision'
  const isInput = session?.mode === 'input'
  const tabs = isVision ? VISION_TABS : TEXT_TABS
  const showLangSelect = session?.action === 'translate' || session?.action === 'ocr_translate'
  const isMultiTurn = turns.length > 1

  // Report the header rect and all interactive controls inside it to the macOS
  // native drag monitor so unfocused clicks drag smoothly without jumping.
  useEffect(() => {
    if (!IS_MAC) return
    const headerEl = headerRef.current
    if (!headerEl) return

    let rafId = 0
    const report = () => {
      const hr = headerEl.getBoundingClientRect()
      if (hr.width <= 0 || hr.height <= 0) return
      const excluded: [number, number, number, number][] = []
      headerEl
        .querySelectorAll('button, select, input, a, [role="button"]')
        .forEach((node) => {
          const r = node.getBoundingClientRect()
          if (r.width > 0 && r.height > 0) {
            excluded.push([r.left, r.top, r.width, r.height])
          }
        })
      void invoke('set_result_drag_regions', {
        header: [hr.left, hr.top, hr.width, hr.height],
        excluded
      })
    }

    const schedule = () => {
      cancelAnimationFrame(rafId)
      rafId = requestAnimationFrame(report)
    }

    schedule()
    const ro = new ResizeObserver(schedule)
    ro.observe(headerEl)
    window.addEventListener('resize', schedule)
    return () => {
      cancelAnimationFrame(rafId)
      ro.disconnect()
      window.removeEventListener('resize', schedule)
    }
  }, [session?.action, session?.mode, isMultiTurn, historyOpen, showLangSelect, pinned])

  const buildPriorHistory = (upToIndex?: number): ChatTurn[] => {
    const slice = typeof upToIndex === 'number' ? turns.slice(0, upToIndex) : turns
    const history: ChatTurn[] = []
    for (const t of slice) {
      if (!t.answer.trim()) continue
      if (t.question === null) {
        const seedPrompt = isVision
          ? `请执行${t.title}`
          : `针对以下内容执行${t.title}：\n${(isInput ? inputDraft : session?.text || '').trim()}`
        history.push({ role: 'user', content: seedPrompt })
        history.push({ role: 'assistant', content: t.answer.trim() })
      } else {
        history.push({ role: 'user', content: t.question.trim() })
        history.push({ role: 'assistant', content: t.answer.trim() })
      }
    }
    return history.slice(-12)
  }

  const rerun = async (overrides?: {
    action?: string
    text?: string
    targetLang?: string
    followup?: string
    replaceTurnId?: string | null
    historyBeforeTurnIndex?: number
    bypassCache?: boolean
  }) => {
    if (!session) return
    const nextAction = overrides?.action ?? session.action
    const nextLang = overrides?.targetLang ?? session.targetLang
    const followupQuestion = overrides?.followup?.trim() || undefined
    const isFollowup = Boolean(followupQuestion)

    if (!isFollowup) {
      pendingFollowupRef.current = null
      setConversationId(null)
    } else if (followupQuestion) {
      pendingFollowupRef.current = {
        question: followupQuestion,
        replaceTurnId: overrides?.replaceTurnId ?? null
      }
    }

    const priorHistory = isFollowup ? buildPriorHistory(overrides?.historyBeforeTurnIndex) : []

    if (session.mode === 'vision') {
      await invoke('rerun_vision_action', {
        action: nextAction,
        targetLang: nextLang,
        followup: followupQuestion ?? null,
        history: isFollowup ? priorHistory : null,
        conversationId: isFollowup ? conversationId : null
      })
      return
    }

    const queryText = (overrides?.text ?? (isInput ? inputDraft : session.text)).trim()
    if (!queryText) {
      setSession({ ...session, action: nextAction, targetLang: nextLang })
      inputRef.current?.focus()
      return
    }

    await invoke('trigger_toolbar_action', {
      req: {
        action: nextAction,
        text: queryText,
        targetLang: nextLang,
        followup: followupQuestion,
        history: isFollowup ? priorHistory : undefined,
        conversationId: isFollowup ? conversationId : null,
        bypassCache: overrides?.bypassCache ?? false,
        editable: session.editable,
        mode: isInput ? 'input' : 'text'
      }
    })
  }

  const retrySpecificTurn = async (idx: number) => {
    const target = turns[idx]
    if (!target || anyStreaming) return
    if (idx === 0 || target.question === null) {
      await rerun({ bypassCache: true })
      return
    }
    await rerun({
      followup: target.question,
      replaceTurnId: target.id,
      historyBeforeTurnIndex: idx,
      bypassCache: true
    })
  }

  const toggleSpeak = (key: string, text: string) => {
    if (!text.trim()) return
    if (speakingKey === key || speakingLoadingKey === key) {
      stopSpeaking()
      setSpeakingKey(null)
      setSpeakingLoadingKey(null)
      return
    }
    speakText(text, {
      onLoading: () => {
        setSpeakingKey(null)
        setSpeakingLoadingKey(key)
      },
      onStart: () => {
        setSpeakingLoadingKey((prev) => (prev === key ? null : prev))
        setSpeakingKey(key)
      },
      onEnd: () => {
        setSpeakingLoadingKey((prev) => (prev === key ? null : prev))
        setSpeakingKey((prev) => (prev === key ? null : prev))
      }
    })
  }

  const togglePin = async () => {
    const seq = ++pinSeqRef.current
    const next = !pinned
    setPinned(next)
    try {
      const saved = await invoke<boolean>('set_result_pinned', { pinned: next })
      if (pinSeqRef.current === seq) setPinned(Boolean(saved))
    } catch {
      if (pinSeqRef.current === seq) setPinned(!next)
    }
  }

  const handleCopyText = async (key: string, text: string) => {
    if (!text.trim()) return
    await invoke('copy_text', { text: text.trim() })
    setCopiedKey(key)
    setTimeout(() => {
      setCopiedKey((prev) => (prev === key ? null : prev))
    }, 1400)
  }

  const handleReplace = async () => {
    if (!latestAnswer.trim()) return
    await invoke('replace_selection_text', { text: latestAnswer.trim() })
  }

  const handleFollowupSubmit = async (e: React.FormEvent) => {
    e.preventDefault()
    const q = followup.trim()
    if (!q || !session || anyStreaming) return
    setFollowup('')
    await rerun({ followup: q })
  }

  const openHistoryDrawer = async () => {
    const next = !historyOpen
    setHistoryOpen(next)
    if (next) {
      await refreshHistory()
    }
  }

  const loadFromHistory = (item: HistoryItem) => {
    stopSpeaking()
    setSpeakingKey(null)
    setSpeakingLoadingKey(null)
    const histReqId = `hist_${item.id}`
    activeReqRef.current = histReqId
    pendingFollowupRef.current = null
    setHistoryOpen(false)
    setChannel('history')
    setConversationId(null)
    setShowJumpBottom(false)
    setShowJumpTop(false)
    const act = item.action.startsWith('ocr_') ? 'translate' : item.action
    setSession({
      requestId: histReqId,
      mode: 'text',
      action: act,
      text: item.sourceText,
      targetLang: item.targetLang || 'zh',
      editable: false,
      isWord: false,
      imageDataUrl: null
    })
    setTurns([
      {
        id: histReqId,
        question: null,
        title: ACTION_TITLE[act] || '历史记录',
        answer: item.resultText,
        streaming: false,
        statusHint: '',
        errorInfo: null,
        channel: 'history'
      }
    ])
  }

  const renderSpeakIcon = (key: string, size: number) => {
    if (speakingLoadingKey === key) return <Loader2 size={size} className="spin" />
    if (speakingKey === key) return <VolumeX size={size} />
    return <Volume2 size={size} />
  }

  const renderErrorBox = (
    err: { code: string; message: string },
    retryIdx: number
  ) => (
    <div
      className={`error-box ${
        err.code === 'not_logged_in' || err.code === 'auth_expired' ? 'auth' : ''
      }`}
    >
      <div>{err.message}</div>
      <div className="error-actions">
        {(err.code === 'not_logged_in' || err.code === 'auth_expired') && (
          <button
            type="button"
            className="btn btn-primary btn-sm"
            onClick={() => {
              void invoke('open_settings')
              void invoke('start_inline_doubao_qr', { forceFresh: err.code === 'auth_expired' })
            }}
          >
            <QrCode size={13} />
            扫码登录豆包
          </button>
        )}
        {err.code === 'risk_control' && (
          <button
            type="button"
            className="btn btn-primary btn-sm"
            onClick={() => void invoke('open_doubao_captcha')}
          >
            <ShieldAlert size={13} />
            打开验证窗
          </button>
        )}
        <button type="button" className="btn btn-sm" onClick={() => void retrySpecificTurn(retryIdx)}>
          <RotateCcw size={12} />
          重试本轮
        </button>
        <button
          type="button"
          className="btn btn-sm"
          onClick={() => void invoke('open_settings')}
        >
          <Settings size={12} />
          设置
        </button>
      </div>
    </div>
  )

  const singleTurn = turns.length === 1 ? turns[0] : null
  const showFollowupBar = !isInput || turns.length > 0

  return (
    <div className="result-shell">
      <div className="result-card">
        {/* Draggable compact top bar */}
        <div
          ref={headerRef}
          className="result-header"
          data-tauri-drag-region={!IS_MAC ? true : undefined}
        >
          <div className="result-tabs">
            {tabs.map((t) => (
              <button
                key={t.id}
                type="button"
                className={`result-tab ${session?.action === t.id ? 'active' : ''}`}
                onClick={() => void rerun({ action: t.id })}
              >
                {t.label}
              </button>
            ))}
          </div>

          <div className="result-tools">
            {isMultiTurn && !historyOpen && (
              <button
                type="button"
                className="turn-count-pill"
                onClick={() => (showJumpBottom ? scrollToBottom(true) : scrollToTop())}
                title="点击在最早一轮与最新一轮对话之间快速切换"
              >
                {turns.length} 轮对话
              </button>
            )}

            {showLangSelect && session && (
              <select
                className="lang-select"
                value={session.targetLang}
                onChange={(e) => void rerun({ targetLang: e.target.value })}
                title="切换目标语言"
              >
                {TARGET_LANGUAGES.filter((l) => l.code !== 'auto').map((l) => (
                  <option key={l.code} value={l.code}>
                    {l.label}
                  </option>
                ))}
              </select>
            )}

            {isVision && (
              <button
                type="button"
                className="icon-btn"
                onClick={() => void invoke('start_screen_capture', { hideSettings: false })}
                title="重新框选截图"
              >
                <ScanText size={14} />
              </button>
            )}

            <button
              type="button"
              className={`icon-btn ${historyOpen ? 'active' : ''}`}
              onClick={() => void openHistoryDrawer()}
              title="最近查词历史与收藏"
            >
              <Clock size={14} />
            </button>

            <button
              type="button"
              className={`icon-btn ${pinned ? 'active' : ''}`}
              onClick={() => void togglePin()}
              title={pinned ? '取消固定窗口' : '固定窗口（点击外部不关闭）'}
            >
              <Pin size={14} />
            </button>
            <button
              type="button"
              className="icon-btn"
              onClick={closeResultWindow}
              title="关闭 (Esc)"
            >
              <X size={15} />
            </button>
          </div>
        </div>

        {/* Standalone Quick Input textarea (Alt+Q) */}
        {isInput && !historyOpen && (
          <div className="quick-input-wrap">
            <textarea
              ref={inputRef}
              className="quick-input-box"
              rows={2}
              placeholder="输入或粘贴中英文单词、段落… 按 Enter 立即翻译/解析，Shift+Enter 换行"
              value={inputDraft}
              onChange={(e) => setInputDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !e.shiftKey) {
                  e.preventDefault()
                  void rerun({ text: inputDraft })
                }
              }}
            />
            <div className="quick-input-actions">
              {inputDraft.trim() && (
                <button
                  type="button"
                  className={`icon-btn ${speakingKey === 'source' || speakingLoadingKey === 'source' ? 'active' : ''}`}
                  onClick={() => toggleSpeak('source', inputDraft)}
                  title="豆包语音朗读输入内容"
                >
                  {renderSpeakIcon('source', 13)}
                </button>
              )}
              <button
                type="button"
                className="btn btn-primary btn-sm"
                disabled={!inputDraft.trim() || anyStreaming}
                onClick={() => void rerun({ text: inputDraft })}
              >
                <Send size={12} />
                发送
              </button>
            </div>
          </div>
        )}

        {/* Vision thumbnail bar when in screenshot OCR mode */}
        {isVision && !historyOpen && session?.imageDataUrl && (
          <div className={`vision-thumb-strip ${thumbExpanded ? 'expanded' : ''}`}>
            <div className="vision-thumb-row" onClick={() => setThumbExpanded((v) => !v)}>
              <img src={session.imageDataUrl} alt="已框选截图" className="vision-thumb-img" />
              <span className="vision-thumb-label">
                <ImageIcon size={12} />
                {thumbExpanded ? '点击收起截图预览' : '已框选截图 · 点击展开大图'}
              </span>
              <span className="icon-btn" aria-hidden="true">
                {thumbExpanded ? <ChevronUp size={14} /> : <ChevronDown size={14} />}
              </span>
            </div>
            {thumbExpanded && (
              <div className="vision-thumb-large">
                <img src={session.imageDataUrl} alt="截图原图预览" />
              </div>
            )}
          </div>
        )}

        {/* Collapsible source text bar with inline Doubao neural TTS speaker */}
        {!isVision && !isInput && !historyOpen && session?.text && (
          <div className={`source-strip ${sourceExpanded ? 'expanded' : ''}`}>
            <span
              className="source-text"
              onClick={() => setSourceExpanded((v) => !v)}
              title="点击展开或折叠原文"
            >
              {session.text}
            </span>
            <div className="source-actions">
              <button
                type="button"
                className={`icon-btn ${speakingKey === 'source' || speakingLoadingKey === 'source' ? 'active' : ''}`}
                onClick={(e) => {
                  e.stopPropagation()
                  toggleSpeak('source', session.text)
                }}
                title={
                  speakingLoadingKey === 'source'
                    ? '正在合成豆包语音…'
                    : speakingKey === 'source'
                      ? '停止朗读'
                      : '豆包语音朗读原文 / 单词发音'
                }
              >
                {renderSpeakIcon('source', 14)}
              </button>
              {session.text.length > 34 && (
                <button
                  type="button"
                  className="icon-btn"
                  onClick={() => setSourceExpanded((v) => !v)}
                  title={sourceExpanded ? '折叠原文' : '展开原文'}
                >
                  {sourceExpanded ? <ChevronUp size={14} /> : <ChevronDown size={14} />}
                </button>
              )}
            </div>
          </div>
        )}

        {/* Scrollable body (single result OR multi-turn conversation timeline OR history drawer) */}
        <div className="result-body-wrap">
          <div className="result-body" ref={bodyRef} onScroll={updateScrollIndicators}>
            {historyOpen ? (
              <div className="history-drawer">
                <div className="history-drawer-head">
                  <span>最近查词与收藏（点击回看）</span>
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={() => void invoke('open_settings')}
                  >
                    打开完整生词本
                  </button>
                </div>
                {historyItems.length === 0 ? (
                  <div className="empty-hint">暂无历史记录，划词或按 Alt+Q 查词后自动记录。</div>
                ) : (
                  historyItems.map((it) => (
                    <div
                      key={it.id}
                      className="history-mini-item"
                      onClick={() => loadFromHistory(it)}
                    >
                      <div className="history-mini-main">
                        <div className="history-mini-src">{it.sourceText || '[截图识图]'}</div>
                        <div className="history-mini-res">{it.resultText}</div>
                      </div>
                      <button
                        type="button"
                        className={`icon-btn ${it.starred ? 'star-on' : ''}`}
                        onClick={(e) => {
                          e.stopPropagation()
                          void invoke('toggle_history_star', { id: it.id }).then(() => refreshHistory())
                        }}
                        title={it.starred ? '取消生词收藏' : '加入生词收藏'}
                      >
                        <Star size={13} fill={it.starred ? 'currentColor' : 'none'} />
                      </button>
                    </div>
                  ))
                )}
              </div>
            ) : isMultiTurn ? (
              <div className="chat-thread">
                {turns.map((turn, idx) => (
                  <div key={turn.id} className="chat-turn-group">
                    {turn.question !== null && (
                      <div className="chat-user-row">
                        <div className="chat-user-bubble">{turn.question}</div>
                      </div>
                    )}
                    <div className="chat-assistant-card">
                      <div className="chat-turn-head">
                        <span className="chat-turn-badge">{turn.title}</span>
                        <div className="chat-turn-actions">
                          {turn.answer.trim() && (
                            <>
                              <button
                                type="button"
                                className={`chat-mini-btn ${
                                  speakingKey === turn.id || speakingLoadingKey === turn.id
                                    ? 'active'
                                    : ''
                                }`}
                                onClick={() => toggleSpeak(turn.id, turn.answer)}
                                title="朗读此轮回复"
                              >
                                {renderSpeakIcon(turn.id, 12)}
                              </button>
                              <button
                                type="button"
                                className="chat-mini-btn"
                                onClick={() => void handleCopyText(turn.id, turn.answer)}
                                title="复制此轮回复"
                              >
                                {copiedKey === turn.id ? <Check size={12} /> : <Copy size={12} />}
                              </button>
                            </>
                          )}
                          {!anyStreaming && (
                            <button
                              type="button"
                              className="chat-mini-btn"
                              onClick={() => void retrySpecificTurn(idx)}
                              title="重新生成此轮回复"
                            >
                              <RotateCcw size={11} />
                            </button>
                          )}
                        </div>
                      </div>

                      {turn.errorInfo ? (
                        renderErrorBox(turn.errorInfo, idx)
                      ) : turn.answer ? (
                        <div>
                          <SimpleMarkdown content={turn.answer} />
                          {turn.streaming && <span className="streaming-dot" />}
                        </div>
                      ) : turn.streaming ? (
                        <div className="loading-state">
                          <Loader2 size={14} className="spin" />
                          <span>{turn.statusHint || '正在思考…'}</span>
                        </div>
                      ) : null}
                    </div>
                  </div>
                ))}
              </div>
            ) : singleTurn ? (
              singleTurn.errorInfo ? (
                renderErrorBox(singleTurn.errorInfo, 0)
              ) : singleTurn.answer ? (
                <div>
                  <SimpleMarkdown content={singleTurn.answer} />
                  {singleTurn.streaming && <span className="streaming-dot" />}
                </div>
              ) : singleTurn.streaming ? (
                <div className="loading-state">
                  <Loader2 size={15} className="spin" />
                  <span>
                    {singleTurn.statusHint || (isVision ? '豆包正在识图解析…' : '正在思考…')}
                  </span>
                </div>
              ) : null
            ) : (
              <div className="empty-hint">
                在上方输入任意单词或段落并按 <strong>Enter</strong>，即可流式翻译或解析（支持词典音标、多语种翻译与语音朗读）。
              </div>
            )}
          </div>

          {/* Quick jump buttons when scrolling through multi-turn history */}
          {!historyOpen && isMultiTurn && (showJumpTop || showJumpBottom) && (
            <div className="chat-jump-bar">
              {showJumpTop && !showJumpBottom && (
                <button
                  type="button"
                  className="chat-jump-btn"
                  onClick={scrollToTop}
                  title="回到最初回答"
                >
                  <ArrowUp size={12} />
                  最早一轮
                </button>
              )}
              {showJumpBottom && (
                <button
                  type="button"
                  className="chat-jump-btn"
                  onClick={() => scrollToBottom(true)}
                  title="滑到最新对话"
                >
                  <ArrowDown size={12} />
                  最新回复
                </button>
              )}
            </div>
          )}
        </div>

        {/* Footer with quick follow-up + channel badge + Doubao neural TTS + copy / replace */}
        <div className="result-footer">
          {showFollowupBar && (
            <form className="followup-row" onSubmit={(e) => void handleFollowupSubmit(e)}>
              <input
                type="text"
                className="followup-input"
                placeholder={
                  isVision
                    ? '针对这张截图继续追问… (Enter，可上下滚动查看全部对话)'
                    : '针对这段内容继续追问… (Enter，可上下滚动回看历史对话)'
                }
                value={followup}
                onChange={(e) => setFollowup(e.target.value)}
              />
              <button
                type="submit"
                className="icon-btn"
                disabled={!followup.trim() || anyStreaming}
                title="发送追问"
              >
                <Send size={13} />
              </button>
            </form>
          )}

          <div className="footer-meta">
            <span className="channel-tag">
              <span className={channel === 'doubao_webview' ? 'dot-amber' : 'dot-green'} />
              {CHANNEL_LABEL[channel] || '轻划 PickBar'}
            </span>

            <div className="footer-btns">
              <button
                type="button"
                className={`icon-btn ${
                  latestTurn &&
                  (speakingKey === latestTurn.id || speakingLoadingKey === latestTurn.id)
                    ? 'active'
                    : ''
                }`}
                onClick={() => latestTurn && toggleSpeak(latestTurn.id, latestAnswer)}
                disabled={!latestAnswer.trim()}
                title={
                  latestTurn && speakingLoadingKey === latestTurn.id
                    ? '正在合成豆包语音…'
                    : latestTurn && speakingKey === latestTurn.id
                      ? '停止朗读'
                      : '豆包语音朗读最新回复'
                }
              >
                {renderSpeakIcon(latestTurn?.id || 'footer', 13)}
              </button>
              <button
                type="button"
                className="btn btn-sm"
                onClick={() =>
                  turns.length > 0
                    ? void retrySpecificTurn(turns.length - 1)
                    : void rerun({ bypassCache: true })
                }
                disabled={anyStreaming || (isInput && !inputDraft.trim() && turns.length === 0)}
                title={isMultiTurn ? '重新生成最新一轮回复' : '重新生成'}
              >
                <RotateCcw size={12} />
                重试
              </button>
              <button
                type="button"
                className="btn btn-sm"
                onClick={() => void handleCopyText('footer', latestAnswer)}
                disabled={!latestAnswer.trim()}
                title={isMultiTurn ? '复制最新一轮回复' : '复制结果'}
              >
                {copiedKey === 'footer' ? <Check size={12} /> : <Copy size={12} />}
                {copiedKey === 'footer' ? '已复制' : '复制'}
              </button>
              {!isVision && !isInput && session?.editable && (
                <button
                  type="button"
                  className="btn btn-primary btn-sm"
                  onClick={() => void handleReplace()}
                  disabled={!latestAnswer.trim() || anyStreaming}
                  title="将最新回复直接替换到原输入框选区"
                >
                  <Replace size={12} />
                  原位替换
                </button>
              )}
            </div>
          </div>
        </div>
      </div>
      {RESIZE_HANDLES.map((h) => (
        <div
          key={h.dir}
          className={h.className}
          onMouseDown={handleResizeMouseDown(h.dir)}
          aria-hidden="true"
        />
      ))}
    </div>
  )
}
