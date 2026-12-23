/* Silent sound & music backend for Casio fx-9860GII (no audio hardware). */

#include "doomtype.h"
#include "sounds.h"
#include "i_sound.h"

const int snd_samplerate = 11025;

void I_InitSound(void) {}
void I_ShutdownSound(void) {}
void I_UpdateSoundParams(int handle, int vol, int sep, int pitch)
{
    (void)handle; (void)vol; (void)sep; (void)pitch;
}
int I_StartSound(int id, int channel, int vol, int sep)
{
    (void)id; (void)channel; (void)vol; (void)sep;
    return -1;
}
void I_StopSound(int channel) { (void)channel; }
boolean I_SoundIsPlaying(int handle) { (void)handle; return false; }
boolean I_AnySoundStillPlaying(void) { return false; }

void I_SetMusicVolume(int volume) { (void)volume; }
void I_PauseSong(int handle) { (void)handle; }
void I_ResumeSong(int handle) { (void)handle; }
void I_PlaySong(int handle, int looping) { (void)handle; (void)looping; }
void I_StopSong(int handle) { (void)handle; }
