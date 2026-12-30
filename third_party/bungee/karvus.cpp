// The one call of Bungee that Karvus uses, as a C function (src/dsp/bungee.rs).
// Nothing may throw across it.

#include <bungee/Bungee.h>

#include <algorithm>
#include <cmath>
#include <vector>

// A whole sound at once. `in`: `channels` after each other, `frames` each; `out` likewise, of `frames_out`.
// `speed`: how fast the input goes by. `ratios`: the pitch every `step` input frames. False: it failed.
extern "C" int karvus_bungee(const float *in, int channels, int rate, int frames, float *out, int frames_out, double speed, const float *ratios, int count, int step)
{
	try {
		if (channels < 1 || frames < 1 || frames_out < 1 || count < 1 || step < 1)
			return 0;
		using namespace Bungee;
		// the tables (Fourier.h, not checked there) and the FFT's stack go by the rate
		rate = std::clamp(rate, 8000, 192000);
		std::fill(out, out + size_t(channels) * frames_out, 0.f);
		Stretcher<Basic> s(SampleRates{rate, rate}, channels);
		auto pitch = [&](double at) {
			const double k = std::clamp(at / step, 0., double(count - 1));
			const int i = std::min(int(k), count - 1), j = std::min(i + 1, count - 1);
			return double(ratios[i]) + (double(ratios[j]) - ratios[i]) * (k - i);
		};
		Request r{};
		r.speed = speed;
		r.pitch = pitch(0);
		r.position = 0;
		r.reset = true;
		s.preroll(r);
		std::vector<float> chunk;
		int done = 0;
		// (a grain gives at least a few samples: this many are enough for any sound)
		for (long long g = 0; g < 1000 + 4LL * frames_out && done < frames_out; g++) {
			const InputChunk want = s.specifyGrain(r);
			const int len = std::max(0, want.end - want.begin);
			chunk.assign(size_t(channels) * len, 0.f);
			const int from = std::max(want.begin, 0), to = std::min(want.end, frames);
			if (from < to)
				for (int c = 0; c < channels; c++)
					std::copy(in + size_t(c) * frames + from, in + size_t(c) * frames + to, chunk.begin() + size_t(c) * len + (from - want.begin));
			s.analyseGrain(chunk.data(), len, std::clamp(-want.begin, 0, len), std::clamp(want.end - frames, 0, len));
			OutputChunk o;
			s.synthesiseGrain(o);
			if (o.frameCount > 0 && o.request[0] && !std::isnan(o.request[0]->position)) {
				// (what comes before the sound begins is left out)
				const double a = o.request[0]->position, b = o.request[1]->position;
				for (int i = 0; i < o.frameCount && done < frames_out; i++)
					if (a + (b - a) * i / o.frameCount >= 0) {
						for (int c = 0; c < channels; c++)
							out[size_t(c) * frames_out + done] = o.data[c * o.channelStride + i];
						done++;
					}
			}
			s.next(r);
			r.pitch = pitch(r.position);
		}
		return 1;
	} catch (...) {
		return 0;
	}
}
