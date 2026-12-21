import com.android.build.api.dsl.ApplicationExtension
import org.gradle.api.DefaultTask
import org.gradle.api.Plugin
import org.gradle.api.Project
import org.gradle.kotlin.dsl.configure
import org.gradle.kotlin.dsl.get

const val TASK_GROUP = "rust"

open class Config {
    lateinit var rootDirRel: String
}

open class RustPlugin : Plugin<Project> {
    private lateinit var config: Config

    override fun apply(project: Project) = with(project) {
        config = extensions.create("rust", Config::class.java)

        // Chaquopy CPython 3.12 ships only arm64-v8a/x86_64; other ABI
        // flavors fail Chaquopy configuration (armFullDebug).
        val defaultAbiList = listOf("arm64-v8a", "x86_64");
        val abiList = (findProperty("abiList") as? String)?.split(',') ?: defaultAbiList

        val defaultArchList = listOf("arm64", "x86_64");
        val archList = (findProperty("archList") as? String)?.split(',') ?: defaultArchList

        val targetsList = (findProperty("targetList") as? String)?.split(',') ?: listOf("aarch64", "x86_64")

        extensions.configure<ApplicationExtension> {
            @Suppress("UnstableApiUsage")
            flavorDimensions.add("abi")
            productFlavors {
                create("universal") {
                    dimension = "abi"
                    ndk {
                        abiFilters += abiList
                    }
                }
                defaultArchList.forEachIndexed { index, arch ->
                    create(arch) {
                        dimension = "abi"
                        ndk {
                            abiFilters.add(defaultAbiList[index])
                        }
                    }
                }
            }
        }

        afterEvaluate {
            // Getrix patch: a second "distribution" flavor dimension
            // (full/play, declared in app/build.gradle.kts) multiplies
            // variants, so merge-task names gain a distribution prefix
            // (mergeFullArm64DebugJniLibFolders). Wire every combination
            // that exists; fall back to the stock names when the
            // dimension is absent. Rust is built per distribution
            // because Cargo features differ (full vs play-safe).
            val distributions = listOf("Full", "Play")
            for (profile in listOf("debug", "release")) {
                val profileCapitalized = profile.replaceFirstChar { it.uppercase() }
                for (dist in distributions) {
                    val distLower = dist.lowercase()
                    val buildTask = tasks.maybeCreate(
                        "rustBuild${dist}Universal$profileCapitalized",
                        DefaultTask::class.java
                    ).apply {
                        group = TASK_GROUP
                        description = "Build dynamic library in $profile mode for all targets ($distLower)"
                    }
                    // Dimension order is abi x distribution (rust plugin
                    // applies first), but accept either ordering.
                    for (name in listOf(
                        "mergeUniversal${dist}${profileCapitalized}JniLibFolders",
                        "merge${dist}Universal${profileCapitalized}JniLibFolders"
                    )) tasks.findByName(name)?.dependsOn(buildTask)
                    for (targetPair in targetsList.withIndex()) {
                        val targetName = targetPair.value
                        val targetArch = archList[targetPair.index]
                        val targetArchCapitalized = targetArch.replaceFirstChar { it.uppercase() }
                        val targetBuildTask = project.tasks.register(
                            "rustBuild${dist}$targetArchCapitalized$profileCapitalized",
                            BuildTask::class.java
                        ) {
                            group = TASK_GROUP
                            description = "Build dynamic library in $profile mode for $targetArch ($distLower)"
                            rootDirRel = config.rootDirRel
                            projectDir = project.projectDir.path
                            target = targetName
                            release = profile == "release"
                            flavor = distLower
                        }
                        buildTask.dependsOn(targetBuildTask)
                        for (name in listOf(
                            "merge$targetArchCapitalized${dist}${profileCapitalized}JniLibFolders",
                            "merge${dist}$targetArchCapitalized${profileCapitalized}JniLibFolders"
                        )) tasks.findByName(name)?.dependsOn(targetBuildTask)
                    }
                }
            }
        }
    }
}