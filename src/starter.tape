# What to write. Also: .png, .txt, .cast, .mp4 and .webm (video needs ffmpeg).
Output "{stem}.gif"

# Settings come first.
Set FontSize 28
Set Width 1000
Set Height 500
Set Theme "Catppuccin Mocha"
Set WindowBar Colorful

# Type a command and run it.
Type "echo $((6 * 7))"
Enter

# Wait until the prompt is back, then check the output. A failed Assert makes
# vhs-rs exit with code 1 and save a picture of the screen.
Wait
Assert /(?m)^42$/

# Hold the last frame.
Sleep 2s
