#pragma once
// The frame JBWhisper hands the "JBWhisper Avatar" camera.
//
// One named file mapping, owned by this media source (it runs in Windows'
// camera Frame Server as LocalService, which may create Global\ objects; a
// normal user process may not). JBWhisper opens it and writes the avatar's
// latest frame; the camera reads it whenever Windows asks for a frame.
//
// Lock-free seqlock: the writer makes `sequence` odd, writes, then makes it
// even. A reader copies only an even, unchanged sequence. Neither side ever
// waits on the other, so a slow or stopped JBWhisper can never stall a call:
// the camera keeps delivering its last frame at its own steady rate.
//
// Layout (little-endian), mirrored in src-tauri/src/avatar/camera.rs:
//   0  u32  magic 'JBWC' (0x4357424A)
//   4  u32  version (1)
//   8  u32  width     (<= JBWC_MAX_SIDE)
//  12  u32  height    (<= JBWC_MAX_SIDE)
//  16  u32  stride    (bytes per row, width * 4)
//  20  u32  reserved
//  24  i64  sequence  (odd while writing)
//  32  u64  written   (GetTickCount64 of the last complete frame)
//  40..64   reserved
//  64  BGRA pixels, top-down, stride bytes per row

#define JBWC_NAME_GLOBAL L"Global\\JBWhisperAvatarCamera"
#define JBWC_NAME_LOCAL L"Local\\JBWhisperAvatarCamera"
#define JBWC_MAGIC 0x4357424Au
#define JBWC_VERSION 1u
#define JBWC_MAX_SIDE 1024u
#define JBWC_HEADER_BYTES 64u
#define JBWC_TOTAL_BYTES (JBWC_HEADER_BYTES + JBWC_MAX_SIDE * JBWC_MAX_SIDE * 4u)

#pragma pack(push, 1)
struct JbwcHeader
{
	UINT32 magic;
	UINT32 version;
	UINT32 width;
	UINT32 height;
	UINT32 stride;
	UINT32 reserved0;
	volatile LONG64 sequence;
	volatile ULONGLONG written;
	BYTE reserved1[24];
};
#pragma pack(pop)
static_assert(sizeof(JbwcHeader) == JBWC_HEADER_BYTES, "header layout");
