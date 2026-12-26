package io.github.just05me.windowshare

import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Icon
import androidx.compose.runtime.setValue
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.mutableStateOf
import androidx.compose.material3.TextButton
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import io.github.just05me.windowshare.net.Laptop
import io.github.just05me.windowshare.net.Laptops
import io.github.just05me.windowshare.ui.AppIcons
import io.github.just05me.windowshare.ui.AppTheme
import io.github.just05me.windowshare.ui.pressable
import io.github.just05me.windowshare.viewer.ViewerActivity

/** Главный экран: одно главное действие - «Подключиться». */
class MainActivity : ComponentActivity() {
    private val laptops = mutableStateOf(emptyList<Laptop>())

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        setContent {
            AppTheme {
                HomeScreen(
                    laptops = laptops.value,
                    onConnect = { startActivity(Intent(this, ViewerActivity::class.java)) },
                    onUnpair = { laptop ->
                        Laptops.remove(this, laptop.public)
                        laptops.value = Laptops.load(this)
                    },
                )
            }
        }
    }

    // После экрана показа список мог измениться (привязали ноутбук).
    override fun onResume() {
        super.onResume()
        laptops.value = Laptops.load(this)
    }
}

@Composable
fun HomeScreen(laptops: List<Laptop>, onConnect: () -> Unit, onUnpair: (Laptop) -> Unit) {
    val colors = MaterialTheme.colorScheme
    var confirmUnpair by remember { mutableStateOf<Laptop?>(null) }
    val laptop = laptops.firstOrNull()
    Column(
        Modifier
            .fillMaxSize()
            .background(colors.background)
            .windowInsetsPadding(WindowInsets.safeDrawing)
            .padding(horizontal = 20.dp),
    ) {
        Spacer(Modifier.height(40.dp))
        Text("Window Share", style = MaterialTheme.typography.headlineLarge, color = colors.onBackground)
        Spacer(Modifier.height(4.dp))
        Text("Экран ноутбука на телефоне", style = MaterialTheme.typography.bodyLarge, color = colors.onSurfaceVariant)
        Spacer(Modifier.height(28.dp))

        Column(
            Modifier.fillMaxWidth().clip(RoundedCornerShape(24.dp)).background(colors.surface).padding(20.dp),
            verticalArrangement = Arrangement.spacedBy(18.dp),
        ) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(14.dp)) {
                Box(
                    Modifier.size(48.dp).clip(CircleShape).background(colors.primary.copy(alpha = 0.15f)),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(AppIcons.Laptop, contentDescription = null, tint = colors.primary)
                }
                Column(Modifier.weight(1f)) {
                    Text(
                        laptop?.let { "«${it.name}»" } ?: "Ноутбук",
                        style = MaterialTheme.typography.titleMedium,
                        color = colors.onSurface,
                    )
                    Text(
                        if (laptop != null) {
                            "Привязан. Нажмите «Подключиться», и ноутбук подключится сам"
                        } else {
                            "Не привязан. Нажмите «Подключиться», затем на ноутбуке в Window Share - «Привязать» и сверьте код"
                        },
                        style = MaterialTheme.typography.bodyMedium,
                        color = colors.onSurfaceVariant,
                    )
                }
            }
            Box(
                Modifier
                    .fillMaxWidth()
                    .height(56.dp)
                    .pressable(onClick = onConnect)
                    .clip(RoundedCornerShape(16.dp))
                    .background(colors.primary),
                contentAlignment = Alignment.Center,
            ) {
                Text("Подключиться", style = MaterialTheme.typography.labelLarge, color = colors.onPrimary)
            }
            if (laptop != null) {
                Text(
                    "Отвязать",
                    style = MaterialTheme.typography.bodyMedium,
                    color = colors.error,
                    modifier = Modifier.align(Alignment.CenterHorizontally).pressable { confirmUnpair = laptop }.padding(6.dp),
                )
            }
        }

        Spacer(Modifier.weight(1f))
        Row(
            Modifier.fillMaxWidth().padding(bottom = 24.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Icon(AppIcons.Wifi, contentDescription = null, tint = colors.onSurfaceVariant, modifier = Modifier.size(18.dp))
            confirmUnpair?.let { target ->
                AlertDialog(
                    onDismissRequest = { confirmUnpair = null },
                    title = { Text("Отвязать «${target.name}»?") },
                    text = { Text("Ноутбук больше не сможет подключиться к телефону, пока вы не привяжете его снова.") },
                    confirmButton = {
                        TextButton(onClick = {
                            onUnpair(target)
                            confirmUnpair = null
                        }) { Text("Отвязать", color = colors.error) }
                    },
                    dismissButton = { TextButton(onClick = { confirmUnpair = null }) { Text("Отмена") } },
                )
            }
            Text(
                "Телефон и ноутбук должны быть в одной сети Wi-Fi. Через мобильный интернет - следующий шаг.",
                style = MaterialTheme.typography.bodySmall,
                color = colors.onSurfaceVariant,
            )
        }
    }
}

@Preview(showBackground = true)
@Composable
private fun HomeScreenPreview() {
    AppTheme { HomeScreen(laptops = emptyList(), onConnect = {}, onUnpair = {}) }
}
