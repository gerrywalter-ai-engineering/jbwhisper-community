/**
 * EN / DE / TH strings for the GPT-Live 1.2 screens (video in Practice,
 * whiteboard, voice and reply-timing settings).
 *
 * The rest of the renderer is still English-only copy inline in components;
 * this table is where new copy goes, so the three languages travel together
 * and a test can check that none is missing. The language comes from
 * `localStorage["jbw.uiLanguage"]` ("en" | "de" | "th"), English otherwise.
 */

export type UiLanguage = 'en' | 'de' | 'th';
export const UI_LANGUAGES: readonly UiLanguage[] = ['en', 'de', 'th'];
export const UI_LANGUAGE_KEY = 'jbw.uiLanguage';

type Entry = Readonly<Record<UiLanguage, string>>;

export const STRINGS = {
  // --- roles ---
  'role.interview': { en: 'Interview', de: 'Interview', th: 'สัมภาษณ์' },
  'role.agent01': { en: 'Agent 01 (interviewer)', de: 'Agent 01 (Interviewer)', th: 'Agent 01 (ผู้สัมภาษณ์)' },
  'role.agent02': { en: 'Agent 02', de: 'Agent 02', th: 'Agent 02' },
  'role.spare': { en: 'Standby session', de: 'Standby-Sitzung', th: 'เซสชันสแตนด์บาย' },

  // --- video bar ---
  'video.title': { en: 'Let GPT-Live see', de: 'GPT-Live sehen lassen', th: 'ให้ GPT-Live มองเห็น' },
  'video.source.camera': { en: 'Camera', de: 'Kamera', th: 'กล้อง' },
  'video.source.window': { en: 'Window', de: 'Fenster', th: 'หน้าต่าง' },
  'video.source.screen': { en: 'Screen', de: 'Bildschirm', th: 'หน้าจอ' },
  'video.source.canvas': { en: 'Whiteboard', de: 'Whiteboard', th: 'ไวท์บอร์ด' },
  'video.sees': { en: 'GPT-Live sees: {what}', de: 'GPT-Live sieht: {what}', th: 'GPT-Live เห็น: {what}' },
  'video.sees.camera': { en: 'your camera', de: 'deine Kamera', th: 'กล้องของคุณ' },
  'video.sees.window': { en: 'a window', de: 'ein Fenster', th: 'หน้าต่างหนึ่ง' },
  'video.sees.screen': { en: 'your screen', de: 'deinen Bildschirm', th: 'หน้าจอของคุณ' },
  'video.sees.canvas': { en: 'the whiteboard', de: 'das Whiteboard', th: 'ไวท์บอร์ด' },
  'video.stop': { en: 'Stop video', de: 'Video stoppen', th: 'หยุดวิดีโอ' },
  'video.off': {
    en: 'Video is off. GPT-Live sees nothing.',
    de: 'Video ist aus. GPT-Live sieht nichts.',
    th: 'วิดีโอปิดอยู่ GPT-Live ไม่เห็นอะไรเลย',
  },
  'video.acquiring': { en: 'Choose what to share…', de: 'Wähle, was du teilen willst…', th: 'เลือกสิ่งที่จะแชร์…' },
  'video.checking': {
    en: 'Checking whether video is allowed…',
    de: 'Prüfe, ob Video erlaubt ist…',
    th: 'กำลังตรวจสอบว่าอนุญาตวิดีโอหรือไม่…',
  },
  'video.denied': { en: 'Video not allowed: {reason}', de: 'Video nicht erlaubt: {reason}', th: 'ไม่อนุญาตวิดีโอ: {reason}' },
  'video.revoked': { en: 'Video was stopped: {reason}', de: 'Video wurde beendet: {reason}', th: 'วิดีโอถูกหยุด: {reason}' },
  'video.ended': { en: 'Sharing ended.', de: 'Teilen beendet.', th: 'การแชร์สิ้นสุดแล้ว' },
  'video.error': {
    en: 'Could not share: {reason}. You can keep talking.',
    de: 'Teilen nicht möglich: {reason}. Du kannst weitersprechen.',
    th: 'แชร์ไม่ได้: {reason} คุณยังพูดต่อได้',
  },
  'video.cancelled': { en: 'Sharing was cancelled.', de: 'Teilen wurde abgebrochen.', th: 'ยกเลิกการแชร์แล้ว' },
  'video.reason.not_allowed': {
    en: 'not allowed in this session',
    de: 'in dieser Sitzung nicht erlaubt',
    th: 'ไม่อนุญาตในเซสชันนี้',
  },
  'video.reason.no_connection': {
    en: 'GPT-Live is not connected over WebRTC',
    de: 'GPT-Live ist nicht über WebRTC verbunden',
    th: 'GPT-Live ไม่ได้เชื่อมต่อผ่าน WebRTC',
  },
  'video.reason.check_failed': {
    en: 'the video check failed',
    de: 'die Video-Prüfung ist fehlgeschlagen',
    th: 'การตรวจสอบวิดีโอล้มเหลว',
  },
  'video.connecting': { en: 'Connecting GPT-Live…', de: 'GPT-Live verbindet…', th: 'กำลังเชื่อมต่อ GPT-Live…' },
  'video.unavailable': {
    en: 'WebRTC unavailable: {detail}. GPT-Live continues without video.',
    de: 'WebRTC nicht verfügbar: {detail}. GPT-Live läuft ohne Video weiter.',
    th: 'ใช้ WebRTC ไม่ได้: {detail} GPT-Live ทำงานต่อโดยไม่มีวิดีโอ',
  },
  'video.notOpen': {
    en: 'Video becomes available once GPT-Live is running.',
    de: 'Video ist verfügbar, sobald GPT-Live läuft.',
    th: 'ใช้วิดีโอได้เมื่อ GPT-Live เริ่มทำงานแล้ว',
  },
  'video.noneAllowed': {
    en: 'Video is not allowed in this session.',
    de: 'Video ist in dieser Sitzung nicht erlaubt.',
    th: 'ไม่อนุญาตวิดีโอในเซสชันนี้',
  },
  'video.limit': {
    en: 'GPT-Live may miss quick movements or misread small text.',
    de: 'GPT-Live kann schnelle Bewegungen übersehen oder kleine Schrift falsch lesen.',
    th: 'GPT-Live อาจพลาดการเคลื่อนไหวที่เร็วหรืออ่านตัวอักษรเล็กผิด',
  },
  'video.cameraPick': { en: 'Which camera', de: 'Welche Kamera', th: 'กล้องตัวไหน' },
  'video.cameraDefault': { en: 'Default camera', de: 'Standardkamera', th: 'กล้องเริ่มต้น' },
  'video.preview': { en: 'What GPT-Live sees', de: 'Was GPT-Live sieht', th: 'สิ่งที่ GPT-Live เห็น' },
  'video.needsKey': {
    en: 'Add your own OpenAI key to use video',
    de: 'Füge deinen eigenen OpenAI-Schlüssel hinzu, um Video zu nutzen',
    th: 'เพิ่มคีย์ OpenAI ของคุณเองเพื่อใช้วิดีโอ',
  },
  'video.practiceHint': {
    en: 'Start Practice with GPT-Live answering, then share your camera, a window, your screen or the whiteboard and ask about it.',
    de: 'Starte Practice mit GPT-Live als Antwortgeber und teile dann Kamera, ein Fenster, deinen Bildschirm oder das Whiteboard und frag dazu.',
    th: 'เริ่ม Practice โดยให้ GPT-Live เป็นผู้ตอบ จากนั้นแชร์กล้อง หน้าต่าง หน้าจอ หรือไวท์บอร์ด แล้วถามเกี่ยวกับสิ่งนั้น',
  },
  'video.cost': {
    en: 'Billed by OpenAI to your key: video $0.07/min, audio $0.05/min (OpenAI pricing).',
    de: 'Rechnet OpenAI über deinen Schlüssel ab: Video $0.07/min, Audio $0.05/min (OpenAI-Preise).',
    th: 'OpenAI เรียกเก็บผ่านคีย์ของคุณ: วิดีโอ $0.07/นาที เสียง $0.05/นาที (ราคาของ OpenAI)',
  },
  'video.costLink': { en: 'OpenAI pricing', de: 'OpenAI-Preise', th: 'ราคาของ OpenAI' },
  'video.waiting': {
    en: 'Waiting for the session to start sharing {what}…',
    de: 'Warte auf die Sitzung, um {what} zu teilen…',
    th: 'กำลังรอเซสชันเพื่อเริ่มแชร์{what}…',
  },

  // --- whiteboard ---
  'wb.label': { en: 'Whiteboard drawing area', de: 'Whiteboard-Zeichenfläche', th: 'พื้นที่วาดไวท์บอร์ด' },
  'wb.pen': { en: 'Pen', de: 'Stift', th: 'ปากกา' },
  'wb.eraser': { en: 'Eraser', de: 'Radierer', th: 'ยางลบ' },
  'wb.text': { en: 'Text', de: 'Text', th: 'ข้อความ' },
  'wb.clear': { en: 'Clear', de: 'Leeren', th: 'ล้าง' },
  'wb.textHint': {
    en: 'Click where the text goes, type, then press Enter.',
    de: 'Klicke, wo der Text hin soll, tippe und drücke Enter.',
    th: 'คลิกตำแหน่งที่จะวางข้อความ พิมพ์ แล้วกด Enter',
  },
  'wb.textInput': { en: 'Whiteboard text', de: 'Whiteboard-Text', th: 'ข้อความบนไวท์บอร์ด' },

  // --- settings ---
  'eagerness.label': { en: 'Reply timing', de: 'Antwort-Timing', th: 'จังหวะการตอบ' },
  'eagerness.hint': {
    en: 'How readily GPT-Live starts a reply during a pause. Applies from the next session.',
    de: 'Wie schnell GPT-Live in einer Pause zu antworten beginnt. Gilt ab der nächsten Sitzung.',
    th: 'GPT-Live จะเริ่มตอบเร็วแค่ไหนเมื่อมีช่วงเงียบ มีผลตั้งแต่เซสชันถัดไป',
  },
  'eagerness.low': { en: 'Patient (low)', de: 'Geduldig (niedrig)', th: 'รอได้นาน (ต่ำ)' },
  'eagerness.medium': { en: 'Balanced (medium)', de: 'Ausgewogen (mittel)', th: 'สมดุล (กลาง)' },
  'eagerness.high': { en: 'Quick (high)', de: 'Schnell (hoch)', th: 'ตอบเร็ว (สูง)' },
  'eagerness.answerer': {
    en: 'Agent 02 (answers in Practice)',
    de: 'Agent 02 (antwortet in Practice)',
    th: 'Agent 02 (ผู้ตอบใน Practice)',
  },
  'transport.label': { en: 'Connection', de: 'Verbindung', th: 'การเชื่อมต่อ' },
  'transport.webrtc': { en: 'WebRTC (video possible)', de: 'WebRTC (Video möglich)', th: 'WebRTC (ใช้วิดีโอได้)' },
  'transport.websocket': { en: 'WebSocket (audio only)', de: 'WebSocket (nur Audio)', th: 'WebSocket (เสียงเท่านั้น)' },
  'transport.hint': {
    en: 'WebRTC carries audio and video. If it fails, JBWhisper falls back to WebSocket on its own.',
    de: 'WebRTC überträgt Audio und Video. Schlägt es fehl, wechselt JBWhisper selbst auf WebSocket.',
    th: 'WebRTC ส่งทั้งเสียงและวิดีโอ หากล้มเหลว JBWhisper จะเปลี่ยนไปใช้ WebSocket เอง',
  },

  // --- voice table languages ---
  'lang.Arabic': { en: 'Arabic', de: 'Arabisch', th: 'อาหรับ' },
  'lang.English': { en: 'English', de: 'Englisch', th: 'อังกฤษ' },
  'lang.Portuguese': { en: 'Portuguese', de: 'Portugiesisch', th: 'โปรตุเกส' },
  'lang.Spanish': { en: 'Spanish', de: 'Spanisch', th: 'สเปน' },
  'lang.German': { en: 'German', de: 'Deutsch', th: 'เยอรมัน' },
  'lang.French': { en: 'French', de: 'Französisch', th: 'ฝรั่งเศส' },
  'lang.Hindi': { en: 'Hindi', de: 'Hindi', th: 'ฮินดี' },
  'lang.Japanese': { en: 'Japanese', de: 'Japanisch', th: 'ญี่ปุ่น' },
  'lang.Korean': { en: 'Korean', de: 'Koreanisch', th: 'เกาหลี' },
  'lang.Mandarin Chinese': { en: 'Mandarin Chinese', de: 'Mandarin-Chinesisch', th: 'จีนกลาง' },
  'lang.Turkish': { en: 'Turkish', de: 'Türkisch', th: 'ตุรกี' },
  'lang.Standard': { en: 'Standard', de: 'Standard', th: 'มาตรฐาน' },
} as const satisfies Record<string, Entry>;

export type StringKey = keyof typeof STRINGS;

export function uiLanguage(): UiLanguage {
  try {
    const saved = globalThis.localStorage?.getItem(UI_LANGUAGE_KEY);
    if (saved === 'de' || saved === 'th' || saved === 'en') return saved;
  } catch {
    // No storage: English.
  }
  return 'en';
}

/** The string in the current (or given) language, with `{name}` filled in. */
export function t(key: StringKey, vars?: Record<string, string>, language: UiLanguage = uiLanguage()): string {
  const entry: Entry = STRINGS[key];
  let text = entry[language] || entry.en;
  if (vars) {
    for (const [name, value] of Object.entries(vars)) text = text.split(`{${name}}`).join(value);
  }
  return text;
}

/** For keys built at runtime (`lang.${language}`); unknown keys fall back. */
export function tMaybe(key: string, fallback: string, vars?: Record<string, string>): string {
  return key in STRINGS ? t(key as StringKey, vars) : fallback;
}
