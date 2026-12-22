# Smoother games and quieter still pictures
- **Each game frame is sent once, as it arrives.** Rubylight no longer repeats a game's picture between two of its frames, and no longer holds frames back after a hitch or when the game misses a refresh of a faster display. Replaying ten recorded 60 fps sessions, 0 to 0.2% of the frames waited more than 3 ms for their turn, where 8.0.1 held back 3 to 33%.
- **A video beside the game** no longer costs game frames. Windows 11 26H2 hands over some pictures twice, and Rubylight then lost track of the game's rhythm: it delayed frames, dropped some and sent others twice.
- **Moving the mouse** no longer holds up the game where the pointer is part of the picture, as with Desktop Duplication.
- **Games that run faster than the stream** are picked up at even steps that follow when their pictures are ready, instead of on a fixed timer.
- **Still pictures cost less.** A picture that stops changing is sent again at the stream's rate, which sharpens it, and then less and less often, down to twice a second. On a VRR display it starts at up to 48 fps, and Desktop stays there. An overlay that reads 2 fps on a still screen is normal. **Static screen refresh rate** still sets a fixed rate for still pictures, now also for one game or device in the stream overrides, and no longer adds pictures to a running game.
- **Phase Lock** keeps its timing while the picture stands still.
- **Browser streams** ask again for a keyframe that got lost, and no longer take one lost packet of a still picture for a full link.
