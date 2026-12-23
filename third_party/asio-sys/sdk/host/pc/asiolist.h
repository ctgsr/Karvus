//------------------------------------------------------------------------
// Project     : ASIO SDK
//
// Category    : Helpers
// Filename    : host/pc/asiolist.h
// Created by  : Steinberg, 05/1996
// Description : Steinberg Audio Stream I/O Helpers
// a simple Windows ASIO host example
//	**** Windows specific ****
//
//-----------------------------------------------------------------------------
// LICENSE
// (c) 2026, Steinberg Media Technologies GmbH, All Rights Reserved
//-----------------------------------------------------------------------------
// Redistribution and use in source and binary forms, with or without modification,
// are permitted provided that the following conditions are met:
// 
//   * Redistributions of source code must retain the above copyright notice, 
//     this list of conditions and the following disclaimer.
//   * Redistributions in binary form must reproduce the above copyright notice,
//     this list of conditions and the following disclaimer in the documentation 
//     and/or other materials provided with the distribution.
//   * Neither the name of the Steinberg Media Technologies nor the names of its
//     contributors may be used to endorse or promote products derived from this 
//     software without specific prior written permission.
// 
// THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND
// ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED 
// WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. 
// IN NO EVENT SHALL THE COPYRIGHT OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, 
// INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, 
// BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, 
// DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF 
// LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE 
// OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE  OF THIS SOFTWARE, EVEN IF ADVISED
// OF THE POSSIBILITY OF SUCH DAMAGE.
//-----------------------------------------------------------------------------

#pragma once

#include <windows.h>
#include <cstdint>

constexpr int DRVERR = -5000;
constexpr int DRVERR_INVALID_PARAM = (DRVERR - 1);
constexpr int DRVERR_DEVICE_ALREADY_OPEN = (DRVERR - 2);
constexpr int DRVERR_DEVICE_NOT_FOUND = (DRVERR - 3);

constexpr int MAXPATHLEN = 512;
constexpr int MAXDRVNAMELEN = 128;

struct asiodrvstruct
{
	int drvID;
	CLSID clsid;
	char dllpath[MAXPATHLEN];
	char drvname[MAXDRVNAMELEN];
	LPVOID asiodrv;
	struct asiodrvstruct* next;
};

using ASIODRVSTRUCT = struct asiodrvstruct;
using LPASIODRVSTRUCT = ASIODRVSTRUCT*;

class AsioDriverList
{
public:
	AsioDriverList ();
	~AsioDriverList ();

	HRESULT asioOpenDriver (int32_t, LPVOID*);
	HRESULT asioCloseDriver (int32_t);

	// nice to have
	int32_t asioGetNumDev () const;
	HRESULT asioGetDriverName (int32_t, char*, int32_t) const;
	HRESULT asioGetDriverPath (int32_t, char*, int32_t) const;
	HRESULT asioGetDriverCLSID (int32_t, CLSID*) const;

	// or use directly access
	LPASIODRVSTRUCT lpdrvlist {nullptr};
	int32_t numdrv {0};
};

using LPASIODRIVERLIST = class AsioDriverList*;
