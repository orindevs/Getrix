import java.io.File
import org.apache.tools.ant.taskdefs.condition.Os
import org.gradle.api.DefaultTask
import org.gradle.api.GradleException
import org.gradle.api.logging.LogLevel
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.TaskAction
import javax.inject.Inject
import org.gradle.process.ExecOperations

abstract class BuildTask : DefaultTask() {
    @get:Inject
    abstract val execOperations: ExecOperations

    @Input
    var rootDirRel: String? = null
    @Input
    var projectDir: String? = null
    @Input
    var target: String? = null
    @Input
    var release: Boolean? = null
    // Getrix distribution flavor: "full" | "play" (null = play-safe).
    @Input
    var flavor: String? = null

    @TaskAction
    fun assemble() {
        val executable = """node""";
        try {
            runTauriCli(executable)
        } catch (e: Exception) {
            if (Os.isFamily(Os.FAMILY_WINDOWS)) {
                // Try different Windows-specific extensions
                val fallbacks = listOf(
                    "$executable.exe",
                    "$executable.cmd",
                    "$executable.bat",
                )

                var lastException: Exception = e
                for (fallback in fallbacks) {
                    try {
                        runTauriCli(fallback)
                        return
                    } catch (fallbackException: Exception) {
                        lastException = fallbackException
                    }
                }
                throw lastException
            } else {
                throw e;
            }
        }
    }

    fun runTauriCli(executable: String) {
        val rootDirRel = rootDirRel ?: throw GradleException("rootDirRel cannot be null")
        val target = target ?: throw GradleException("target cannot be null")
        val release = release ?: throw GradleException("release cannot be null")
        val args = listOf("../../../android-phase1/tools/node_modules/.bin/tauri", "android", "android-studio-script");

        // Fail closed (audit Medium 29, Android part): an unset or
        // unknown flavor defaults to play-safe, never full. The
        // full build sets flavor="full" explicitly per Gradle
        // variant in RustPlugin, so it is unaffected.
        val effectiveFlavor = when (flavor?.lowercase()) {
            "full" -> "full"
            "play", null -> "play"
            else -> throw GradleException(
                "Unknown Getrix flavor '$flavor' (expected full|play)",
            )
        }
        execOperations.exec {
            environment("GETRIX_FLAVOR", effectiveFlavor)
            workingDir(File(projectDir, rootDirRel))
            executable(executable)
            args(args)
            if (logger.isEnabled(LogLevel.DEBUG)) {
                args("-vv")
            } else if (logger.isEnabled(LogLevel.INFO)) {
                args("-v")
            }
            if (release) {
                args("--release")
            }
            // Cargo features come from the Tauri CLI build invocation
            // (`tauri android build -f play-safe`) via its options file;
            // android-studio-script has no --features flag. `full` is
            // the default Cargo feature; play-safe wins if both end up
            // enabled (fail closed in dm-media).
            args(listOf("--target", target))
        }.assertNormalExitValue()
    }
}