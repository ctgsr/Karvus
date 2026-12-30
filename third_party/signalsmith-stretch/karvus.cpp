// The calls of Signalsmith Stretch that Karvus uses, as C functions (src/dsp/signalsmith.rs).
// Nothing may throw across them.

#include "signalsmith-stretch.h"

using Stretch = signalsmith::stretch::SignalsmithStretch<float>;

extern "C" {

void *karvus_ss_new(int channels, float rate, int quick) {
	// the buffers go by the rate: too low a one leaves an interval of 0
	if (!(rate >= 8000.f && rate <= 192000.f))
		return nullptr;
	try {
		auto *s = new Stretch(12345L);
		if (quick) {
			s->configure(channels, int(rate * 0.06f), int(rate * 0.015f), false);
		} else {
			s->presetDefault(channels, rate, false);
		}
		return s;
	} catch (...) {
		return nullptr;
	}
}

void karvus_ss_free(void *s) {
	delete static_cast<Stretch *>(s);
}

int karvus_ss_latency(void *s) {
	auto *x = static_cast<Stretch *>(s);
	return x->inputLatency() + x->outputLatency();
}

int karvus_ss_latency_in(void *s) {
	return static_cast<Stretch *>(s)->inputLatency();
}

int karvus_ss_latency_out(void *s) {
	return static_cast<Stretch *>(s)->outputLatency();
}

// what is heard before the first output; rate: input samples to an output sample
void karvus_ss_seek(void *s, const float *const *in, int frames, double rate) {
	static_cast<Stretch *>(s)->seek(in, frames, rate);
}

// tonality: highest frequency (as a part of the sample rate) that is shifted as a whole, 0 = all
// formant: moves them; keep: they stay where they are while the pitch moves
void karvus_ss_set(void *s, float ratio, float tonality, float formant, int keep) {
	auto *x = static_cast<Stretch *>(s);
	x->setTransposeFactor(ratio, tonality);
	x->setFormantFactor(formant, keep != 0);
}

void karvus_ss_process(void *s, const float *const *in, int frames_in, float *const *out, int frames_out) {
	static_cast<Stretch *>(s)->process(in, frames_in, out, frames_out);
}

}
