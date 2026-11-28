#pragma once

class FrameGenerator
{
	UINT _width;
	UINT _height;
	ULONGLONG _frame;
	MFTIME _prevTime;
	UINT _fps;
	HANDLE _deviceHandle;
	wil::com_ptr_nothrow<ID3D11Texture2D> _texture;
	wil::com_ptr_nothrow<ID2D1RenderTarget> _renderTarget;
	wil::com_ptr_nothrow<ID2D1SolidColorBrush> _whiteBrush;
	wil::com_ptr_nothrow<IDWriteTextFormat> _textFormat;
	wil::com_ptr_nothrow<IDWriteFactory> _dwrite;
	wil::com_ptr_nothrow<IMFTransform> _converter;
	wil::com_ptr_nothrow<IWICBitmap> _bitmap;
	wil::com_ptr_nothrow<IMFDXGIDeviceManager> _dxgiManager;

	// JBWhisper's avatar frame (SharedFrame.h): the mapping, a private copy of
	// the last complete frame, and the GPU bitmap it is drawn from.
	HANDLE _mapping;
	BYTE* _view;
	std::vector<BYTE> _pixels;
	UINT _sourceWidth;
	UINT _sourceHeight;
	LONG64 _lastSequence;
	bool _havePixels;
	bool _pixelsChanged;
	ULONGLONG _nextMappingTry;
	wil::com_ptr_nothrow<ID2D1Bitmap> _avatar;
	UINT _avatarWidth;
	UINT _avatarHeight;

	HRESULT CreateRenderTargetResources(UINT width, UINT height);
	HRESULT EnsureSharedFrame();
	void ReadLatestFrame();
	HRESULT DrawAvatar();

public:
	FrameGenerator() :
		_width(0),
		_height(0),
		_frame(0),
		_fps(0),
		_deviceHandle(nullptr),
		_prevTime(MFGetSystemTime()),
		_mapping(nullptr),
		_view(nullptr),
		_sourceWidth(0),
		_sourceHeight(0),
		_lastSequence(-1),
		_havePixels(false),
		_pixelsChanged(false),
		_nextMappingTry(0),
		_avatarWidth(0),
		_avatarHeight(0)
	{

	}

	~FrameGenerator()
	{
		if (_view)
		{
			UnmapViewOfFile(_view);
		}
		if (_mapping)
		{
			CloseHandle(_mapping);
		}
		if (_dxgiManager && _deviceHandle)
		{
			auto hr = _dxgiManager->CloseDeviceHandle(_deviceHandle); // don't report error at that point
			if (FAILED(hr))
			{
				WINTRACE(L"FrameGenerator CloseDeviceHandle: 0x%08X", hr);
			}
		}
	}

	HRESULT SetD3DManager(IUnknown* manager, UINT width, UINT height);
	const bool HasD3DManager() const;
	HRESULT EnsureRenderTarget(UINT width, UINT height);
	HRESULT Generate(IMFSample* sample, REFGUID format, IMFSample** outSample);
};